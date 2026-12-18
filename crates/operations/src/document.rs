//! Explicit, bounded command capture for local operations.
//!
//! Grant `document` permission before using these operations. `document_start`
//! also requires `capture_consent: true` and explicit retention limits. Output
//! can include echoed secrets. Capture starts with future command boundaries;
//! it does not backfill old output. Native screens also require host permission
//! and separate `screen_capture_consent: true`. Screens include retained scrollback.
//! `document_stop` pauses future capture while retaining history. `document_clear`
//! removes retained history, without promising memory erasure. History and search
//! return only bounded pages and never appear in ordinary observations or sync.
//!
//! Example batch calls after spawning a session:
//!
//! ```text
//! {"tool":"document_start","arguments":{"capture_consent":true,"max_commands":64,"max_bytes":1048576,"max_output_bytes":65536}}
//! {"tool":"document_history","arguments":{"limit":32}}
//! {"tool":"document_search","arguments":{"literal":"error","limit":32}}
//! {"tool":"document_stop","arguments":{}}
//! {"tool":"document_clear","arguments":{}}
//! ```
//!
//! By default, capture allows at most 1,024 commands, 8 MiB retained data, and
//! 64 KiB output per command. Hosts can configure these ceilings through [`Policy`].
//! Oversized command output is explicitly unavailable. Pages contain at most 128
//! entries and 512 KiB of command JSON, regardless of capture policy. Search
//! returns references and UTF-8 byte ranges, not another copy of captured output.
//! `document_output` reads bounded UTF-8 chunks when output exceeds a page limit.
//! Operations never disclose captured screens. A stopped document remains
//! readable until cleared. Start again only after clearing.

use crate::contract::{Failure, latest};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use terminal_engine::{Scheduler, SessionId, document};
mod api;
pub use api::*;

/// Trusted-host capture ceilings, independent of caller consent and permissions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Policy {
    #[schemars(range(min = 1))]
    pub max_commands: usize,
    /// Total retained output and native snapshot payload bytes.
    #[schemars(range(min = 1))]
    pub max_bytes: usize,
    #[schemars(range(min = 1))]
    pub max_output_bytes: usize,
    /// Permit explicit screen capture requests. Snapshots include retained scrollback.
    pub allow_screens: bool,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            max_commands: 1024,
            max_bytes: 8 * 1024 * 1024,
            max_output_bytes: 64 * 1024,
            allow_screens: false,
        }
    }
}

impl Policy {
    pub fn validate(&self) -> Result<(), Failure> {
        if self.max_commands == 0
            || self.max_bytes == 0
            || self.max_output_bytes == 0
            || self.max_output_bytes > self.max_bytes
        {
            return Err(Failure::new(
                "invalid_policy",
                "Capture ceilings must be nonzero; output cannot exceed retained bytes.",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Start {
    #[serde(default = "latest")]
    pub session_id: String,
    /// Explicit consent to capture future command output, including echoed secrets.
    pub capture_consent: bool,
    /// Request native screen snapshots, including retained scrollback.
    #[serde(default)]
    pub capture_screens: bool,
    /// Separate explicit consent to retain native screen snapshots.
    #[serde(default)]
    pub screen_capture_consent: bool,
    #[schemars(range(min = 1))]
    pub max_commands: usize,
    #[schemars(range(min = 1))]
    pub max_bytes: usize,
    #[schemars(range(min = 1))]
    pub max_output_bytes: usize,
}

fn page_size() -> usize {
    32
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct History {
    #[serde(default = "latest")]
    pub session_id: String,
    /// Return entries strictly after this sequence in the current document.
    #[serde(default)]
    pub after: u64,
    #[serde(default = "page_size")]
    #[schemars(range(min = 1, max = 128))]
    pub limit: usize,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Search {
    #[serde(default = "latest")]
    pub session_id: String,
    /// Case-sensitive literal; ranges use UTF-8 byte offsets.
    #[schemars(length(min = 1, max = 4096))]
    pub literal: String,
    /// Skip matches before this offset in the current search result.
    #[serde(default)]
    pub offset: usize,
    #[serde(default = "page_size")]
    #[schemars(range(min = 1, max = 128))]
    pub limit: usize,
}

pub(crate) fn start(
    scheduler: &mut Scheduler,
    id: SessionId,
    request: Start,
    policy: &Policy,
) -> Result<Value, Failure> {
    policy.validate()?;
    if !request.capture_consent {
        return Err(Failure::new(
            "consent_required",
            "Explicit command-output capture consent is required.",
        ));
    }
    if request.capture_screens {
        if !policy.allow_screens {
            return Err(Failure::new(
                "permission_denied",
                "The host does not permit document screen capture.",
            ));
        }
        if !request.screen_capture_consent {
            return Err(Failure::new(
                "consent_required",
                "Separate explicit screen capture consent is required.",
            ));
        }
    }
    // Typed dispatch also enforces host ceilings without projected preparation.
    if !(1..=policy.max_commands).contains(&request.max_commands)
        || !(1..=policy.max_bytes).contains(&request.max_bytes)
        || !(1..=policy.max_output_bytes).contains(&request.max_output_bytes)
        || request.max_output_bytes > request.max_bytes
    {
        return Err(Failure::new(
            "invalid_input",
            "Capture limits must be nonzero and within host ceilings; output cannot exceed retained bytes.",
        ));
    }
    scheduler
        .with_session(id, |session| {
            if session.document().is_some() {
                return Err(Failure::new(
                    "document_exists",
                    "Clear the existing document before starting a new capture.",
                ));
            }
            session
                .start_document({
                    let mut options: document::Options = document::Options::default();
                    options.max_commands = request.max_commands;
                    options.max_bytes = request.max_bytes;
                    options.max_output_bytes = request.max_output_bytes;
                    options.capture_screens = request.capture_screens;
                    options
                })
                .map_err(|error| Failure::new("document_failed", error))?;
            Ok(json!({"session_id":id,"capturing":true}))
        })
        .ok_or_else(missing)?
        .1
}

pub(crate) fn stop(scheduler: &mut Scheduler, id: SessionId) -> Result<Value, Failure> {
    scheduler
        .with_session(id, |session| {
            if session.document().is_none() {
                return Err(disabled());
            }
            session.set_document_capture(false);
            Ok(json!({"session_id":id,"capturing":false}))
        })
        .ok_or_else(missing)?
        .1
}

pub(crate) fn clear(scheduler: &mut Scheduler, id: SessionId) -> Result<Value, Failure> {
    scheduler
        .with_session(id, |session| {
            if let Some(mut document) = session.stop_document() {
                document.clear();
            }
            json!({"session_id":id,"capturing":false,"cleared":true})
        })
        .map(|(_, value)| value)
        .ok_or_else(missing)
}

#[derive(Serialize)]
struct HistoryCommand<'a> {
    reference: document::Reference,
    command_id: u64,
    protocol: &'a terminal_engine::ShellProtocol,
    boundary: document::Boundary,
    exit_code: Option<i32>,
    output: &'a document::Output,
}

#[derive(Serialize)]
struct SearchHit {
    reference: document::Reference,
    range: std::ops::Range<usize>,
}

pub(crate) fn history(
    scheduler: &Scheduler,
    id: SessionId,
    request: History,
) -> Result<Value, Failure> {
    if !(1..=128).contains(&request.limit) {
        return Err(invalid_page());
    }
    let session = scheduler.session(id).ok_or_else(missing)?;
    let document = session.document().ok_or_else(disabled)?;
    let mut commands = document
        .commands()
        .filter(|entry| entry.reference.sequence > request.after);

    // Keep every response below the socket frame bound even with large retained output.
    let mut bytes = 0;
    let mut page = Vec::new();
    let mut has_more = false;
    for command in commands.by_ref() {
        if page.len() == request.limit {
            has_more = true;
            break;
        }
        let value = HistoryCommand {
            reference: command.reference,
            command_id: command.command_id,
            protocol: &command.protocol,
            boundary: command.boundary,
            exit_code: command.exit_code,
            output: &command.output,
        };
        let size = crate::serialization::json_size(&value)
            .map_err(|error| Failure::new("invalid_data", error))?;
        if size > 512 * 1024 {
            return Err(Failure::new(
                "response_too_large",
                "This host document contains a command larger than the history page limit.",
            ));
        }
        if bytes + size > 512 * 1024 {
            has_more = true;
            break;
        }
        bytes += size;
        page.push(value);
    }
    let next_after = page.last().map(|entry| entry.reference.sequence);
    Ok(
        json!({"session_id":id,"capturing":document.is_capturing(),"gaps":document.gaps(),
        "retained_bytes":document.retained_bytes(),"commands":page,"next_after":next_after,"has_more":has_more}),
    )
}

pub(crate) fn search(
    scheduler: &Scheduler,
    id: SessionId,
    request: Search,
) -> Result<Value, Failure> {
    if !(1..=128).contains(&request.limit)
        || request.literal.is_empty()
        || request.literal.len() > 4096
    {
        return Err(invalid_page());
    }
    let session = scheduler.session(id).ok_or_else(missing)?;
    let document = session.document().ok_or_else(disabled)?;
    let mut matches = document.search(&request.literal).skip(request.offset);
    let page: Vec<_> = matches
        .by_ref()
        .take(request.limit)
        .map(|hit| SearchHit {
            reference: hit.reference,
            range: hit.range,
        })
        .collect();
    let next_offset = request.offset.saturating_add(page.len());
    Ok(
        json!({"session_id":id,"matches":page,"next_offset":next_offset,"has_more":matches.next().is_some(),"gaps":document.gaps()}),
    )
}

fn missing() -> Failure {
    Failure::new("missing_session", "The session does not exist.")
}
fn disabled() -> Failure {
    Failure::new(
        "document_disabled",
        "No document capture was explicitly started for this session.",
    )
}
fn invalid_page() -> Failure {
    Failure::new(
        "invalid_input",
        "Use a nonempty literal and a page limit from 1 through 128.",
    )
}

#[cfg(test)]
mod tests;
