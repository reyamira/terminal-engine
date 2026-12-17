//! Projected operation arguments. Transport messages use the shared remote protocol.

use crate::contract::Failure;
use opcon::{Exposure, Surface};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Empty {}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Attach {
    pub session_id: String,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Cursor {
    pub session: String,
    pub sequence: u64,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Sync {
    /// Omit for a full checkpoint. Gaps also produce a full checkpoint.
    #[serde(default)]
    pub since: Option<Cursor>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Watch {
    /// Cursor from the last update. Waits for a change without polling.
    pub since: Cursor,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SemanticCursor {
    pub session: String,
    pub revision: u64,
    pub enabled: bool,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SemanticWatch {
    /// Omit for current host evidence and a snapshot. Otherwise resume this exact session.
    #[serde(default)]
    pub since: Option<SemanticCursor>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct SemanticSnapshot {
    pub intelligence: terminal_engine::TerminalIntelligence,
    pub active_command_id: Option<u64>,
    pub commands: Vec<terminal_engine::SemanticCommand>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct SemanticUpdate {
    pub cursor: SemanticCursor,
    pub timeline: terminal_engine::SemanticTimelineBatch,
    pub snapshot: Option<SemanticSnapshot>,
}

/// The shared remote response envelope, not a local replica observation.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct SemanticResult {
    pub semantic_update: SemanticUpdate,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Send {
    /// Caller-generated UUID. Reuse only to query or deduplicate this exact input.
    pub id: String,
    /// Exact UTF-8 bytes, including any required newline. Never retried automatically.
    pub text: String,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub id: String,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Resize {
    pub columns: u32,
    pub rows: u32,
}

fn page_limit() -> u32 {
    100
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct History {
    #[serde(default)]
    pub after: Option<u64>,
    #[serde(default = "page_limit")]
    pub limit: u32,
}

fn exposures(name: &str, _: &Value) -> Vec<Exposure> {
    let mut cli = Exposure::new(Surface::Cli, name);
    let mut mcp = Exposure::new(Surface::Mcp, name);
    if name == "attach" {
        cli = cli.rename("session", "session_id");
        mcp = mcp.rename("session", "session_id");
    }
    vec![Exposure::new(Surface::Rust, name), cli, mcp]
}

/// Remote terminal operations return the shared protocol's serialized Response.
/// Full update payloads are encoded checkpoints, not terminal text.
#[opcon::service(typescript = false)]
pub trait Remote {
    /// Read this client's public endpoint identity. Does not expose its secret key.
    #[operation(exposures = exposures)]
    fn identity(request: Empty) -> Result<Value, Failure>;
    /// Read redacted connection health without changing remote state.
    #[operation(exposures = exposures)]
    fn diagnostics(request: Empty) -> Result<Value, Failure>;
    /// List sessions on the explicitly authorized remote host.
    #[operation(exposures = exposures)]
    fn list(request: Empty) -> Result<Value, Failure>;
    /// Select one session without claiming input.
    #[operation(exposures = exposures)]
    fn attach(request: Attach) -> Result<Value, Failure>;
    /// Claim exclusive input. Requires local claim permission and remote write access.
    #[operation(exposures = exposures)]
    fn claim(request: Empty) -> Result<Value, Failure>;
    /// Release input ownership without closing the attachment.
    #[operation(exposures = exposures)]
    fn release(request: Empty) -> Result<Value, Failure>;
    /// Read a full checkpoint or ordered deltas from an optional cursor.
    #[operation(exposures = exposures)]
    fn sync(request: Sync) -> Result<Value, Failure>;
    /// Wait for ordered deltas. Cancellation stops this watch, not the session.
    #[operation(exposures = exposures)]
    fn watch(request: Watch) -> Result<Value, Failure>;
    /// Send exact text with an explicit deduplication UUID. Requires input ownership.
    #[operation(exposures = exposures)]
    fn send(request: Send) -> Result<Value, Failure>;
    /// Query input admission and OS delivery. Neither proves child processing.
    #[operation(exposures = exposures)]
    fn receipt(request: Receipt) -> Result<Value, Failure>;
    /// Resize the attached terminal. Requires input ownership and resize permission.
    #[operation(exposures = exposures)]
    fn resize(request: Resize) -> Result<Value, Failure>;
    /// Read an opt-in recorded history page. Requires explicit history permission.
    #[operation(exposures = exposures)]
    fn history(request: History) -> Result<Value, Failure>;
    /// Read a persisted checkpoint. Requires explicit checkpoint and remote history permission.
    #[operation(exposures = exposures)]
    fn checkpoint(request: Empty) -> Result<Value, Failure>;
    /// Read current host semantic evidence and a snapshot. Requires history permission.
    #[operation(exposures = exposures)]
    fn semantic_snapshot(request: Empty) -> Result<SemanticResult, Failure>;
    /// Wait for one bounded semantic page. Gaps require resynchronization, not inferred transitions.
    #[operation(exposures = exposures)]
    fn semantic_watch(request: SemanticWatch) -> Result<SemanticResult, Failure>;
}

impl RemoteContract {
    #[cfg(feature = "mcp")]
    pub(crate) fn decode_projected(
        prepared: opcon::PreparedCall,
    ) -> Result<RemoteRequest, opcon::ContractError> {
        Self::decode_validated(prepared)
    }
}
