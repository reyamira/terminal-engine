//! Typed document pages; snapshots stay behind an explicit export grant.
use super::*;
pub use document::{Boundary as DocumentBoundary, Unavailable as DocumentUnavailable};
use terminal_engine::document;

#[uniffi::remote(Enum)]
#[non_exhaustive]
pub enum DocumentBoundary {
    Completed,
    Prompt,
    ProcessExit,
    Reset,
    ContextExit,
}
#[uniffi::remote(Enum)]
#[non_exhaustive]
pub enum DocumentUnavailable {
    Privacy,
    MissingStart,
    MissingCompletion,
    GridUnavailable,
    Capacity,
    CaptureFailed,
    Disabled,
}

#[derive(uniffi::Enum)]
pub enum DocumentOutput {
    Available { text: String },
    Unavailable { reason: DocumentUnavailable },
}
#[derive(uniffi::Enum)]
pub enum DocumentExitFilter {
    Any,
    Success,
    Failure,
    Code { code: i32 },
    Unknown,
}
#[derive(uniffi::Enum)]
pub enum DocumentAvailability {
    Any,
    Available,
    Unavailable,
}
#[derive(uniffi::Enum)]
pub enum DocumentOrder {
    OldestFirst,
    NewestFirst,
}

#[derive(uniffi::Record)]
pub struct DocumentQuery {
    pub literal: Option<String>,
    pub exit: DocumentExitFilter,
    pub boundary: Option<DocumentBoundary>,
    pub availability: DocumentAvailability,
    pub after: Option<DocumentReference>,
    pub before: Option<DocumentReference>,
    pub order: DocumentOrder,
}
impl DocumentQuery {
    pub(super) fn native(self) -> Result<document::Query> {
        Ok(document::Query {
            literal: self.literal,
            exit: match self.exit {
                DocumentExitFilter::Any => document::ExitFilter::Any,
                DocumentExitFilter::Success => document::ExitFilter::Success,
                DocumentExitFilter::Failure => document::ExitFilter::Failure,
                DocumentExitFilter::Code { code } => document::ExitFilter::Code(code),
                DocumentExitFilter::Unknown => document::ExitFilter::Unknown,
            },
            boundary: self.boundary,
            availability: match self.availability {
                DocumentAvailability::Any => document::Availability::Any,
                DocumentAvailability::Available => document::Availability::Available,
                DocumentAvailability::Unavailable => document::Availability::Unavailable,
            },
            after: self.after.map(DocumentReference::native).transpose()?,
            before: self.before.map(DocumentReference::native).transpose()?,
            order: match self.order {
                DocumentOrder::OldestFirst => document::Order::OldestFirst,
                DocumentOrder::NewestFirst => document::Order::NewestFirst,
            },
        })
    }
}

#[derive(uniffi::Record)]
pub struct DocumentCommand {
    pub reference: DocumentReference,
    pub command_id: u64,
    pub protocol: crate::ShellProtocol,
    pub boundary: DocumentBoundary,
    pub exit_code: Option<i32>,
    pub output: DocumentOutput,
}
impl From<&document::Command> for DocumentCommand {
    fn from(command: &document::Command) -> Self {
        Self {
            reference: reference(command.reference),
            command_id: command.command_id,
            protocol: command.protocol,
            boundary: command.boundary,
            exit_code: command.exit_code,
            output: match &command.output {
                document::Output::Available(text) => {
                    DocumentOutput::Available { text: text.clone() }
                }
                document::Output::Unavailable(reason) => {
                    DocumentOutput::Unavailable { reason: *reason }
                }
            },
        }
    }
}
#[derive(uniffi::Record)]
pub struct DocumentGaps {
    pub evicted_commands: u64,
    pub dropped_through: Option<DocumentReference>,
    pub resets: u64,
    pub started_mid_command: bool,
    pub initial_state_unknown: bool,
}
impl From<document::Gaps> for DocumentGaps {
    fn from(gaps: document::Gaps) -> Self {
        Self {
            evicted_commands: gaps.evicted_commands,
            dropped_through: gaps.dropped_through.map(reference),
            resets: gaps.resets,
            started_mid_command: gaps.started_mid_command,
            initial_state_unknown: gaps.initial_state_unknown,
        }
    }
}
#[derive(uniffi::Record)]
pub struct DocumentPage {
    pub commands: Vec<DocumentCommand>,
    /// Opaque native cursor. Reuse only with the same query and document.
    pub next_cursor: Option<String>,
    pub gaps: DocumentGaps,
}
fn reference(value: document::Reference) -> DocumentReference {
    DocumentReference {
        document_id: value.document.to_string(),
        sequence: value.sequence,
    }
}
pub(super) fn page(
    doc: &document::Document,
    query: document::Query,
    cursor: Option<String>,
    limit: u32,
) -> Result<DocumentPage> {
    let cursor: Option<document::PageCursor> = cursor
        .map(|cursor| serde_json::from_str(&cursor).map_err(invalid))
        .transpose()?;
    let page = doc
        .page(&query, cursor.as_ref(), limit as usize)
        .map_err(crate::engine)?;
    let bytes = page
        .commands
        .iter()
        .filter_map(|command| command.output.text())
        .map(str::len)
        .sum::<usize>();
    if bytes > 8 * 1024 * 1024 {
        return Err(invalid(
            "document page exceeds 8 MiB; request fewer commands",
        ));
    }
    Ok(DocumentPage {
        commands: page
            .commands
            .into_iter()
            .map(DocumentCommand::from)
            .collect(),
        next_cursor: page
            .next
            .map(|cursor| serde_json::to_string(&cursor).map_err(crate::internal))
            .transpose()?,
        gaps: page.gaps.into(),
    })
}

#[uniffi::export]
impl Session {
    /// Read typed captured commands, without native screens. None means no retained document.
    /// Limits are 1..=256 commands and 8 MiB of output per response.
    pub fn document_page(
        &self,
        query: DocumentQuery,
        cursor: Option<String>,
        limit: u32,
    ) -> Result<Option<DocumentPage>> {
        let query = query.native()?;
        self.local(|reply| Request::DocumentPage(query, cursor, limit, reply))
    }

    /// Export matching records under explicit output and screen disclosure choices.
    /// False omits that payload; max_bytes bounds the encoded export, not retained capture.
    pub fn export_document(
        &self,
        query: DocumentQuery,
        output: bool,
        screens: bool,
        max_bytes: u64,
    ) -> Result<Option<Vec<u8>>> {
        let query = query.native()?;
        let max_bytes = max_bytes.try_into().map_err(invalid)?;
        self.local(|reply| {
            Request::DocumentExportFiltered(
                query,
                document::ExportPrivacy { output, screens },
                max_bytes,
                reply,
            )
        })
    }
}
