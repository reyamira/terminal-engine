//! Typed public document payloads. Native queries own filtering and cursor validation.
use super::*;

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct Reference {
    pub document: String,
    pub sequence: u64,
}
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Unavailable {
    Privacy,
    MissingStart,
    MissingCompletion,
    GridUnavailable,
    Capacity,
    CaptureFailed,
    Disabled,
}
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "status", content = "value", rename_all = "snake_case")]
pub enum Output {
    Available(String),
    Unavailable(Unavailable),
}
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Boundary {
    Completed,
    Prompt,
    ProcessExit,
    Reset,
    ContextExit,
}
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct CommandResult {
    pub reference: Reference,
    pub command_id: u64,
    pub protocol: terminal_engine::ShellProtocol,
    pub boundary: Boundary,
    pub exit_code: Option<i32>,
    pub output: Output,
}
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct Gaps {
    pub evicted_commands: u64,
    pub dropped_through: Option<Reference>,
    pub resets: u64,
    pub started_mid_command: bool,
    pub initial_state_unknown: bool,
}
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct CaptureState {
    pub session_id: String,
    pub capturing: bool,
}
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct Cleared {
    pub session_id: String,
    pub capturing: bool,
    pub cleared: bool,
}
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct HistoryResult {
    pub session_id: String,
    pub capturing: bool,
    pub gaps: Gaps,
    pub retained_bytes: usize,
    pub commands: Vec<CommandResult>,
    pub next_after: Option<u64>,
    pub has_more: bool,
}
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct MatchRange {
    pub start: usize,
    pub end: usize,
}
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct SearchMatch {
    pub reference: Reference,
    pub range: MatchRange,
}
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct SearchResult {
    pub session_id: String,
    pub matches: Vec<SearchMatch>,
    pub next_offset: usize,
    pub has_more: bool,
    pub gaps: Gaps,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum ExitFilter {
    #[default]
    Any,
    Success,
    Failure,
    Code(i32),
    Unknown,
}
#[derive(Debug, Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum Availability {
    #[default]
    Any,
    Available,
    Unavailable,
}
#[derive(Debug, Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum Order {
    #[default]
    OldestFirst,
    NewestFirst,
}
#[derive(Debug, Serialize, Deserialize, JsonSchema, Default)]
#[serde(default)]
pub struct QuerySchema {
    pub literal: Option<String>,
    pub exit: ExitFilter,
    pub boundary: Option<Boundary>,
    pub availability: Availability,
    pub after: Option<Reference>,
    pub before: Option<Reference>,
    pub order: Order,
}

fn include_output() -> bool {
    true
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PageRequest {
    #[serde(default = "latest")]
    pub session_id: String,
    #[serde(default)]
    #[schemars(with = "QuerySchema")]
    pub query: document::Query,
    /// Opaque native cursor from the preceding page with the same query.
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default = "page_size")]
    #[schemars(range(min = 1, max = 128))]
    pub limit: usize,
    /// Include captured output. Disable this to obtain references to oversized output.
    #[serde(default = "include_output")]
    pub output: bool,
}
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct PageResult {
    pub session_id: String,
    pub commands: Vec<CommandResult>,
    pub next_cursor: Option<String>,
    pub gaps: Gaps,
}
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExportRequest {
    #[serde(default = "latest")]
    pub session_id: String,
    #[serde(default)]
    #[schemars(with = "QuerySchema")]
    pub query: document::Query,
    /// Explicit consent to include captured command output. Defaults to metadata only.
    #[serde(default)]
    pub output: bool,
    #[schemars(range(min = 1, max = 524288))]
    pub max_bytes: usize,
}
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct ExportResult {
    /// Bounded native document JSON. Screens are never disclosed by operations.
    pub document_json: String,
}

fn output_chunk_size() -> usize {
    64 * 1024
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OutputRequest {
    #[serde(default = "latest")]
    pub session_id: String,
    #[schemars(with = "Reference")]
    pub reference: document::Reference,
    /// UTF-8 byte offset into the immutable captured output.
    #[serde(default)]
    pub offset: usize,
    /// Maximum text bytes, before JSON escaping. Must fit the next UTF-8 character.
    #[serde(default = "output_chunk_size")]
    #[schemars(range(min = 1, max = 65536))]
    pub max_bytes: usize,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct OutputResult {
    pub session_id: String,
    #[schemars(with = "Reference")]
    pub reference: document::Reference,
    pub output: Output,
    pub next_offset: Option<usize>,
    /// Full output length, or null when output is unavailable.
    pub total_bytes: Option<usize>,
}

#[derive(Serialize)]
#[serde(tag = "status", content = "value", rename_all = "snake_case")]
enum OutputChunk<'a> {
    Available(&'a str),
    Unavailable(document::Unavailable),
}

pub(crate) fn output(
    scheduler: &Scheduler,
    id: SessionId,
    request: OutputRequest,
) -> Result<Value, Failure> {
    if !(1..=65536).contains(&request.max_bytes) {
        return Err(Failure::new(
            "invalid_input",
            "Output chunk max_bytes must be from 1 through 65536.",
        ));
    }
    let session = scheduler.session(id).ok_or_else(missing)?;
    let document = session.document().ok_or_else(disabled)?;
    let command = document.command(request.reference).ok_or_else(|| {
        Failure::new(
            "missing_command",
            "The command reference is missing, cleared, or evicted.",
        )
    })?;
    let (output, next_offset, total_bytes) = match &command.output {
        document::Output::Available(text) => {
            if !text.is_char_boundary(request.offset) {
                return Err(Failure::new(
                    "invalid_input",
                    "Output offset must be a UTF-8 boundary within the captured output.",
                ));
            }
            let mut end = request
                .offset
                .saturating_add(request.max_bytes)
                .min(text.len());
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            if end == request.offset && end < text.len() {
                return Err(Failure::new(
                    "invalid_input",
                    "Output chunk max_bytes must fit the next UTF-8 character.",
                ));
            }
            (
                OutputChunk::Available(&text[request.offset..end]),
                (end < text.len()).then_some(end),
                Some(text.len()),
            )
        }
        document::Output::Unavailable(reason) => {
            if request.offset != 0 {
                return Err(Failure::new(
                    "invalid_input",
                    "Unavailable output requires an offset of zero.",
                ));
            }
            (OutputChunk::Unavailable(*reason), None, None)
        }
    };
    Ok(json!({
        "session_id": id,
        "reference": command.reference,
        "output": output,
        "next_offset": next_offset,
        "total_bytes": total_bytes
    }))
}

pub(crate) fn page(
    scheduler: &Scheduler,
    id: SessionId,
    request: PageRequest,
) -> Result<Value, Failure> {
    if !(1..=128).contains(&request.limit) {
        return Err(invalid_page());
    }
    let session = scheduler.session(id).ok_or_else(missing)?;
    let document = session.document().ok_or_else(disabled)?;
    let cursor: Option<document::PageCursor> = request
        .cursor
        .map(|cursor| {
            serde_json::from_str(&cursor).map_err(|error| Failure::new("invalid_cursor", error))
        })
        .transpose()?;
    let page = document
        .page(&request.query, cursor.as_ref(), request.limit)
        .map_err(|error| Failure::new("invalid_cursor", error))?;
    let redacted_output = document::Output::Unavailable(document::Unavailable::Privacy);
    let commands: Vec<_> = page
        .commands
        .into_iter()
        .map(|command| HistoryCommand {
            reference: command.reference,
            command_id: command.command_id,
            protocol: &command.protocol,
            boundary: command.boundary,
            exit_code: command.exit_code,
            output: if request.output {
                &command.output
            } else {
                &redacted_output
            },
        })
        .collect();
    if crate::serialization::json_size(&commands)
        .map_err(|error| Failure::new("invalid_data", error))?
        > 512 * 1024
    {
        return Err(Failure::new(
            "response_too_large",
            "Request fewer commands to stay below the document page byte limit.",
        ));
    }
    let next_cursor = page
        .next
        .map(|cursor| {
            serde_json::to_string(&cursor).map_err(|error| Failure::new("invalid_data", error))
        })
        .transpose()?;
    Ok(json!({"session_id":id,"commands":commands,"next_cursor":next_cursor,"gaps":page.gaps}))
}

pub(crate) fn export(
    scheduler: &Scheduler,
    id: SessionId,
    request: ExportRequest,
) -> Result<Value, Failure> {
    if !(1..=512 * 1024).contains(&request.max_bytes) {
        return Err(invalid_page());
    }
    let session = scheduler.session(id).ok_or_else(missing)?;
    let document = session.document().ok_or_else(disabled)?;
    let bytes = document
        .export_json(
            &request.query,
            document::ExportPrivacy {
                output: request.output,
                screens: false,
            },
            request.max_bytes,
        )
        .map_err(|error| Failure::new("document_export_failed", error))?;
    let document_json =
        String::from_utf8(bytes).map_err(|error| Failure::new("invalid_data", error))?;
    Ok(json!({"document_json":document_json}))
}
