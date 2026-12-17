//! Explicit, bounded command capture for local operations.
//!
//! Grant `document` permission before using these operations. `document_start`
//! also requires `capture_consent: true` and explicit retention limits. Output
//! can include echoed secrets. Capture starts with future command boundaries;
//! it does not backfill old output. Native screens are never captured here.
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
//! Capture allows at most 1,024 commands, 8 MiB retained output, and 64 KiB per
//! command. Oversized command output is explicitly unavailable. Pages contain at
//! most 128 entries and 512 KiB of command JSON. Search returns references and
//! UTF-8 byte ranges, not another copy of captured output. A stopped document
//! remains readable until cleared. Start again only after clearing.

use crate::contract::{Failure, latest};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use terminal_engine::{Scheduler, SessionId, document};

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Start {
    #[serde(default = "latest")]
    pub session_id: String,
    /// Explicit consent to capture future command output, including echoed secrets.
    pub capture_consent: bool,
    #[schemars(range(min = 1, max = 1024))]
    pub max_commands: usize,
    #[schemars(range(min = 1, max = 8388608))]
    pub max_bytes: usize,
    #[schemars(range(min = 1, max = 65536))]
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
) -> Result<Value, Failure> {
    if !request.capture_consent {
        return Err(Failure::new(
            "consent_required",
            "Explicit command-output capture consent is required.",
        ));
    }
    // Typed dispatch also enforces limits; it does not require projected preparation.
    if !(1..=1024).contains(&request.max_commands)
        || !(1..=8 * 1024 * 1024).contains(&request.max_bytes)
        || !(1..=64 * 1024).contains(&request.max_output_bytes)
        || request.max_output_bytes > request.max_bytes
    {
        return Err(Failure::new(
            "invalid_input",
            "Capture limits must be nonzero and bounded; output cannot exceed retained bytes.",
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
                .start_document(document::Options {
                    max_commands: request.max_commands,
                    max_bytes: request.max_bytes,
                    max_output_bytes: request.max_output_bytes,
                    capture_screens: false,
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

struct CountBytes(usize);
impl std::io::Write for CountBytes {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 = self.0.saturating_add(bytes.len());
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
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
        let mut counter = CountBytes(0);
        serde_json::to_writer(&mut counter, &value)
            .map_err(|error| Failure::new("invalid_data", error))?;
        let size = counter.0;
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
