//! Opt-in, bounded command history independent of the live terminal grid.
//!
//! Explicit OSC completion freezes output before later bytes can overwrite it.
//! Missing boundaries never become successful commands or empty output. Capture
//! includes echoed secrets and screen contents; terminal reports grant no authority.
//! Nothing is captured until [`crate::Session::start_document`] is called.
//!
//! `max_bytes` bounds retained text and snapshot payloads. `max_commands` bounds
//! metadata and fixed-size search indexes. Pending fresh-output evidence and
//! temporary formatter buffers are bounded by `max_output_bytes`. Allocator
//! overhead and caller-owned exports are additional.
//! Disabling capture affects future entries; [`Document::clear`] removes old data.
//! Memory erasure is not guaranteed. Full exports include sensitive snapshots.
//!
//! [`Query`] provides structured filters; [`Document::export_json`] redacts by default.
//! ```
//! use terminal_engine::{Session, SessionOptions};
//! use terminal_engine::document::Options;
//! # fn main() -> terminal_engine::Result<()> {
//! let mut session = Session::replay(SessionOptions::default())?;
//! session.start_document(Options::default())?;
//! session.feed(b"\x1b]133;C\x07hello\x1b]133;D;0\x07\r\n")?;
//! let document = session.stop_document().unwrap();
//! let hit = document.search("hello").next().unwrap();
//! assert_eq!(document.resolve(hit.reference), Some("hello"));
//! # Ok(())
//! # }
//! ```

#[cfg(feature = "history-store")]
mod archive;
mod capture;
mod comparison;
mod export;
mod history;
mod query;
mod result;
mod subscription;
#[cfg(feature = "history-store")]
pub use archive::{
    Archive, ArchiveCursor, ArchiveHistoryCursor, ArchiveHistoryPage, ArchiveLimits, ArchivePage,
    ArchiveQuery, ArchivedCommand, ArchivedExecution,
};
pub use comparison::{Comparison, OutputComparison};
pub use export::ExportPrivacy;
pub use history::{Filter, HistoryCursor, HistoryPage, HistoryQuery, search_history_query};
pub use query::{
    Availability, ExitFilter, HistoryMatch, Navigation, Order, Page, PageCursor, Query,
    search_history,
};
pub use result::{
    CommandKey, CommandResult, Diagnostics, ExecutionMetadata, ExecutionResult, Outcome,
    OutputWindow,
};
pub use subscription::{Changes, Subscription};
mod session;
#[cfg(test)]
mod tests;

pub(crate) use capture::text as capture_text;

use crate::{CommandBoundary, CommandRecord, Result, Session, SessionOptions, ShellProtocol};
use serde::{Deserialize, Serialize};
use std::{collections::VecDeque, ops::Range};

/// A reference belongs to one document, not a terminal row or recycled slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Reference {
    pub document: uuid::Uuid,
    pub sequence: u64,
}

#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct Options {
    pub max_commands: usize,
    /// Total retained output and native snapshot payload bytes.
    pub max_bytes: usize,
    /// A larger output is unavailable, never a silently truncated prefix.
    pub max_output_bytes: usize,
    /// Native snapshots contain the whole screen and retained scrollback.
    pub capture_screens: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            max_commands: 256,
            max_bytes: 8 * 1024 * 1024,
            max_output_bytes: 1024 * 1024,
            capture_screens: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Unavailable {
    Privacy,
    MissingStart,
    MissingCompletion,
    GridUnavailable,
    Capacity,
    CaptureFailed,
    Disabled,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", content = "value", rename_all = "snake_case")]
pub enum Output {
    Available(String),
    Unavailable(Unavailable),
}

impl Output {
    pub fn text(&self) -> Option<&str> {
        match self {
            Self::Available(text) => Some(text),
            Self::Unavailable(_) => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Boundary {
    Completed,
    Prompt,
    ProcessExit,
    Reset,
    ContextExit,
}

#[derive(Debug, Serialize)]
#[serde(tag = "status", content = "value", rename_all = "snake_case")]
pub enum Screen {
    Snapshot(Vec<u8>),
    Unavailable(Unavailable),
}

/// Immutable command data. Command text, cwd, and host input are not collected.
#[derive(Debug, Serialize)]
pub struct Command {
    pub reference: Reference,
    pub command_id: u64,
    pub protocol: ShellProtocol,
    pub boundary: Boundary,
    pub exit_code: Option<i32>,
    pub execution: ExecutionMetadata,
    pub output: Output,
    pub screen: Screen,
    #[serde(skip)]
    index: [u64; 4],
}

impl Command {
    /// Restore a new process-free session under current host policy.
    /// The snapshot cannot restore transport handles or host permissions.
    pub fn restore_screen(&self, options: SessionOptions) -> Result<Option<Session>> {
        match &self.screen {
            Screen::Snapshot(snapshot) => Session::restore(snapshot, options).map(Some),
            Screen::Unavailable(_) => Ok(None),
        }
    }

    fn bytes(&self) -> usize {
        self.output.text().map_or(0, str::len)
            + match &self.screen {
                Screen::Snapshot(bytes) => bytes.len(),
                Screen::Unavailable(_) => 0,
            }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchMatch {
    pub reference: Reference,
    /// UTF-8 byte range in immutable output.
    pub range: Range<usize>,
}

/// Gaps remain explicit after eviction, privacy changes, and parser resets.
#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct Gaps {
    pub evicted_commands: u64,
    pub dropped_through: Option<Reference>,
    pub resets: u64,
    /// Capture started after a command's output-start marker.
    pub started_mid_command: bool,
    /// Legacy recording checkpoints do not say whether a command was active.
    pub initial_state_unknown: bool,
}

#[derive(Debug)]
pub struct Document {
    id: uuid::Uuid,
    options: Options,
    commands: VecDeque<Command>,
    next_sequence: u64,
    retained_bytes: usize,
    capture: bool,
    pending_screen: Option<Reference>,
    gaps: Gaps,
    notifications: std::sync::OnceLock<std::sync::Arc<subscription::Notifications>>,
    // Highest command ID already active at opt-in, including suspended ancestors.
    initial_command: Option<u64>,
    private_through: Option<u64>,
    screens_private: bool,
    #[cfg(feature = "history-store")]
    archive: Option<(crate::SessionId, Archive)>,
}

impl Document {
    pub(crate) fn new(options: Options, initial_command: Option<u64>) -> Result<Self> {
        if options.max_commands == 0 {
            return Err("document max_commands must be nonzero".into());
        }
        Ok(Self {
            id: uuid::Uuid::new_v4(),
            options,
            commands: VecDeque::new(),
            next_sequence: 0,
            retained_bytes: 0,
            capture: true,
            pending_screen: None,
            gaps: Gaps {
                started_mid_command: initial_command.is_some(),
                ..Gaps::default()
            },
            notifications: Default::default(),
            initial_command,
            private_through: None,
            screens_private: false,
            #[cfg(feature = "history-store")]
            archive: None,
        })
    }

    /// Capture settings applied at creation. Check `is_capturing` for current activity.
    pub fn options(&self) -> Options {
        self.options
    }

    pub fn commands(&self) -> impl DoubleEndedIterator<Item = &Command> + ExactSizeIterator {
        self.commands.iter()
    }

    pub fn gaps(&self) -> Gaps {
        self.gaps
    }
    pub fn retained_bytes(&self) -> usize {
        self.retained_bytes
    }
    pub fn is_capturing(&self) -> bool {
        self.capture
    }

    pub fn command(&self, reference: Reference) -> Option<&Command> {
        (reference.document == self.id)
            .then(|| {
                self.commands
                    .iter()
                    .find(|entry| entry.reference == reference)
            })
            .flatten()
    }

    pub fn resolve(&self, reference: Reference) -> Option<&str> {
        self.command(reference)?.output.text()
    }

    /// Strict predecessor, even when the supplied reference has been evicted.
    pub fn previous_command(&self, reference: Reference) -> Option<&Command> {
        if reference.document != self.id {
            return None;
        }
        self.commands
            .iter()
            .rev()
            .find(|entry| entry.reference.sequence < reference.sequence)
    }

    pub fn next_command(&self, reference: Reference) -> Option<&Command> {
        if reference.document != self.id {
            return None;
        }
        self.commands
            .iter()
            .find(|entry| entry.reference.sequence > reference.sequence)
    }

    /// Fixed-size trigram indexes reject impossible entries before exact matching.
    /// Matches are case-sensitive, non-overlapping, and yielded lazily in stream order.
    pub fn search<'a>(&'a self, literal: &'a str) -> impl Iterator<Item = SearchMatch> + 'a {
        let index = index(literal);
        self.commands
            .iter()
            .take(if literal.is_empty() { 0 } else { usize::MAX })
            .filter(move |entry| {
                entry
                    .index
                    .iter()
                    .zip(index)
                    .all(|(have, need)| have & need == need)
            })
            .flat_map(move |entry| {
                entry.output.text().into_iter().flat_map(move |text| {
                    text.match_indices(literal)
                        .map(move |(start, matched)| SearchMatch {
                            reference: entry.reference,
                            range: start..start + matched.len(),
                        })
                })
            })
    }

    /// Export structured immutable data, including explicit gaps and availability.
    /// There is deliberately no import API for untrusted native snapshots.
    pub fn to_json(&self) -> Result<Vec<u8>> {
        self.export_json(
            &Query::default(),
            ExportPrivacy {
                output: true,
                screens: true,
            },
            usize::MAX,
        )
    }

    /// Drop all retained content. Existing references never resolve to new entries.
    pub fn clear(&mut self) {
        while !self.commands.is_empty() {
            self.evict();
        }
        self.commands.shrink_to_fit();
        self.pending_screen = None;
        self.notify();
    }

    pub(crate) fn started_before_capture(&self, command_id: u64) -> bool {
        self.initial_command.is_some_and(|id| command_id <= id)
    }

    pub(crate) fn output_limit(&self, command_id: u64) -> Option<usize> {
        (self.capture && !self.private_through.is_some_and(|id| command_id <= id))
            .then_some(self.options.max_output_bytes.min(self.options.max_bytes))
    }

    pub(crate) fn screens_private(&self) -> bool {
        self.screens_private
    }

    pub(crate) fn observe(&mut self, record: CommandRecord, output: Output, reset: bool) {
        if self
            .commands
            .back()
            .is_some_and(|entry| entry.command_id == record.id.0)
        {
            return;
        }
        self.next_sequence = self
            .next_sequence
            .checked_add(1)
            .expect("document references exhausted");
        let reference = Reference {
            document: self.id,
            sequence: self.next_sequence,
        };
        let boundary = if reset {
            Boundary::Reset
        } else {
            match record.boundary {
                Some(CommandBoundary::CommandEnd) => Boundary::Completed,
                Some(CommandBoundary::ProcessExit) => Boundary::ProcessExit,
                Some(CommandBoundary::ContextExit) => Boundary::ContextExit,
                _ => Boundary::Prompt,
            }
        };
        let private = self.output_limit(record.id.0).is_none();
        let output = if private {
            Output::Unavailable(Unavailable::Privacy)
        } else if self.started_before_capture(record.id.0) {
            Output::Unavailable(Unavailable::MissingStart)
        } else {
            output
        };
        let output = if output
            .text()
            .is_some_and(|text| text.len() > self.options.max_bytes)
        {
            Output::Unavailable(Unavailable::Capacity)
        } else {
            output
        };
        let index = output.text().map_or([0; 4], index);
        let command = Command {
            reference,
            command_id: record.id.0,
            protocol: record.protocol,
            boundary,
            exit_code: if boundary == Boundary::Completed {
                record.exit_code
            } else {
                None
            },
            execution: ExecutionMetadata {
                parent_id: record.parent_id.map(|id| id.0),
                prompt_id: record.prompt_id.map(|id| id.0),
                duration: record.duration(),
            },
            output,
            screen: Screen::Unavailable(if private || self.screens_private {
                Unavailable::Privacy
            } else {
                Unavailable::Disabled
            }),
            index,
        };
        while self.commands.len() >= self.options.max_commands
            || self.retained_bytes > self.options.max_bytes - command.bytes()
        {
            self.evict();
        }
        #[cfg(feature = "history-store")]
        if let Some((source, archive)) = &self.archive
            && !private
        {
            archive.enqueue(*source, &command);
        }
        self.retained_bytes += command.bytes();
        self.commands.push_back(command);
        self.pending_screen = (!private
            && !self.screens_private
            && self.options.capture_screens
            && boundary == Boundary::Completed)
            .then_some(reference);
        self.notify();
    }

    pub(crate) fn reset(&mut self) {
        self.gaps.resets = self.gaps.resets.saturating_add(1);
        self.notify();
    }

    fn evict(&mut self) {
        if let Some(command) = self.commands.pop_front() {
            self.retained_bytes -= command.bytes();
            self.gaps.evicted_commands = self.gaps.evicted_commands.saturating_add(1);
            self.gaps.dropped_through = Some(command.reference);
        }
    }
}

fn index(text: &str) -> [u64; 4] {
    let mut index = [0; 4];
    for gram in text.as_bytes().windows(3) {
        let hash = (usize::from(gram[0]) * 31 + usize::from(gram[1])) * 31 + usize::from(gram[2]);
        let bit = hash & 255;
        index[bit / 64] |= 1 << (bit % 64);
    }
    index
}
