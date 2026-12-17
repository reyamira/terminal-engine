//! The socket projection is separate from terminal CLI, MCP, and Rust discovery.

use crate::{capture, contract, document};
use contract::Failure;
use opcon::{Exposure, JsonValue, Surface};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use terminal_engine::attachment::SyncCursor;

pub fn surface() -> Surface {
    Surface::Named("socket".into())
}

fn socket_only(name: &str, _: &Value) -> Vec<Exposure> {
    let mut exposure = Exposure::new(surface(), name);
    if name == "spawn" {
        exposure = exposure.rename("executable", "program");
    } else if !matches!(
        name,
        "list" | "manifest" | "attach" | "detach" | "claim" | "release" | "sync" | "delivery"
    ) {
        exposure = exposure.rename("session", "session_id");
    }
    vec![exposure]
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Empty {}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Attach {
    /// Existing session UUID from spawn or list.
    pub session: String,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Sync {
    /// Opaque cursor from the last applied sync response; omit for a full snapshot.
    #[serde(default)]
    pub cursor: Option<SyncCursor>,
}

#[opcon::service(typescript = false)]
pub trait Socket {
    /// Read this socket surface's manifest and fingerprint. Does not attach or claim.
    #[operation(exposures = socket_only)]
    async fn manifest(request: Empty) -> Result<JsonValue, Failure>;
    /// List persistent sessions and this connection's input ownership.
    #[operation(exposures = socket_only)]
    async fn list(request: Empty) -> Result<JsonValue, Failure>;
    /// Attach an existing session without claiming input.
    #[operation(exposures = socket_only)]
    async fn attach(request: Attach) -> Result<JsonValue, Failure>;
    /// Detach and release this connection's input ownership.
    #[operation(exposures = socket_only)]
    async fn detach(request: Empty) -> Result<JsonValue, Failure>;
    /// Claim exclusive input for this connection's attached session.
    #[operation(exposures = socket_only)]
    async fn claim(request: Empty) -> Result<JsonValue, Failure>;
    /// Release this connection's input ownership.
    #[operation(exposures = socket_only)]
    async fn release(request: Empty) -> Result<JsonValue, Failure>;
    /// Read incremental state, or full state after a gap or host restart.
    #[operation(exposures = socket_only)]
    async fn sync(request: Sync) -> Result<JsonValue, Failure>;
    /// Start a PTY process and attach without claiming input. Requires spawn permission.
    #[operation(exposures = socket_only)]
    async fn spawn(request: contract::Spawn) -> Result<JsonValue, Failure>;
    /// Read this connection's attached terminal state.
    #[operation(exposures = socket_only)]
    async fn observe(request: contract::Observe) -> Result<JsonValue, Failure>;
    /// Read redacted native health for this connection's attached terminal.
    #[operation(exposures = socket_only)]
    async fn diagnostics(request: contract::Observe) -> Result<JsonValue, Failure>;
    /// Capture read-only native synchronization and condition evidence.
    #[operation(exposures = socket_only)]
    async fn capture(request: capture::CaptureRequest) -> Result<JsonValue, Failure>;
    /// Send exact text. Requires host permission and this connection's input lease.
    #[operation(exposures = socket_only)]
    async fn send(request: contract::Send) -> Result<JsonValue, Failure>;
    /// Query OS delivery of an input receipt; this does not prove child processing.
    #[operation(exposures = socket_only)]
    async fn delivery(request: contract::Delivery) -> Result<JsonValue, Failure>;
    /// Wait without blocking other connections; disconnect cancels this wait.
    #[operation(exposures = socket_only)]
    async fn wait(request: contract::Wait) -> Result<JsonValue, Failure>;
    /// Execute ordered input and expectations. Requires host permission and input lease.
    #[operation(exposures = socket_only)]
    async fn interact(request: contract::Interact) -> Result<JsonValue, Failure>;
    /// Resize this connection's terminal. Requires host permission and input lease.
    #[operation(exposures = socket_only)]
    async fn resize(request: contract::Resize) -> Result<JsonValue, Failure>;
    /// Terminate the attached process. Requires host permission and input lease.
    #[operation(exposures = socket_only)]
    async fn terminate(request: contract::Terminate) -> Result<JsonValue, Failure>;
    /// Begin bounded future command-output capture. Requires document permission, explicit consent, and input lease. Never captures screens.
    #[operation(exposures = socket_only)]
    async fn document_start(request: document::Start) -> Result<JsonValue, Failure>;
    /// Stop future capture but retain history. Requires document permission and input lease.
    #[operation(exposures = socket_only)]
    async fn document_stop(request: contract::Observe) -> Result<JsonValue, Failure>;
    /// Stop capture and remove history. Requires document permission and input lease.
    #[operation(exposures = socket_only)]
    async fn document_clear(request: contract::Observe) -> Result<JsonValue, Failure>;
    /// Read bounded command history explicitly. Requires document permission.
    #[operation(exposures = socket_only)]
    async fn document_history(request: document::History) -> Result<JsonValue, Failure>;
    /// Search captured output with a case-sensitive literal. Requires document permission.
    #[operation(exposures = socket_only)]
    async fn document_search(request: document::Search) -> Result<JsonValue, Failure>;
}
