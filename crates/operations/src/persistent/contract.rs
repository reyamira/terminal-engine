//! The socket projection is separate from terminal CLI, MCP, and Rust discovery.

use crate::{capture, contract, document};
use contract::Failure;
use opcon::{Exposure, JsonValue, Surface};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use terminal_engine::attachment::SyncCursor;

/// Already projected JSON with the shared terminal result schema.
/// This avoids decoding and encoding payloads again in the socket adapter.
#[derive(Debug, Serialize, Deserialize)]
#[serde(bound = "")]
#[serde(transparent)]
pub struct Payload<T> {
    value: JsonValue,
    #[serde(skip)]
    marker: std::marker::PhantomData<fn() -> T>,
}
impl<T> From<JsonValue> for Payload<T> {
    fn from(value: JsonValue) -> Self {
        Self {
            value,
            marker: std::marker::PhantomData,
        }
    }
}
impl<T: JsonSchema> JsonSchema for Payload<T> {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        T::schema_name()
    }
    fn schema_id() -> std::borrow::Cow<'static, str> {
        T::schema_id()
    }
    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        T::json_schema(generator)
    }
}

pub fn surface() -> Surface {
    Surface::Named("socket".into())
}

fn socket_only(name: &str, _: &Value) -> Vec<Exposure> {
    let mut exposure = Exposure::new(surface(), name);
    if name == "spawn" {
        exposure = exposure.rename("executable", "program");
    } else if !matches!(
        name,
        "list"
            | "manifest"
            | "attach"
            | "detach"
            | "claim"
            | "release"
            | "sync"
            | "delivery"
            | "workflow"
    ) {
        exposure = exposure.rename("session", "session_id");
    }
    vec![exposure]
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Empty {}

/// Effective terminal policies and the persistent service's resource limits.
#[derive(Debug, Serialize, JsonSchema)]
pub struct EffectiveConfiguration {
    #[serde(flatten)]
    pub terminal: crate::policy::EffectiveConfig,
    pub persistent_service: super::PersistentServiceConfig,
}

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
    /// Read effective host policy and optional attached-session policy without claiming input.
    #[operation(exposures = socket_only)]
    async fn effective_config(
        request: contract::ConfigurationRequest,
    ) -> Result<Payload<EffectiveConfiguration>, Failure>;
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
    async fn spawn(request: contract::Spawn) -> Result<Payload<contract::Snapshot>, Failure>;
    /// Read this connection's attached terminal state.
    #[operation(exposures = socket_only)]
    async fn observe(request: contract::Observe) -> Result<Payload<contract::Snapshot>, Failure>;
    /// Read redacted native health for this connection's attached terminal.
    #[operation(exposures = socket_only)]
    async fn diagnostics(
        request: contract::Observe,
    ) -> Result<Payload<terminal_engine::SessionDiagnostics>, Failure>;
    /// Capture read-only native synchronization and condition evidence.
    #[operation(exposures = socket_only)]
    async fn capture(
        request: capture::CaptureRequest,
    ) -> Result<Payload<capture::Captured>, Failure>;
    /// Send exact text. Requires host permission and this connection's input lease.
    #[operation(exposures = socket_only)]
    async fn send(request: contract::Send) -> Result<Payload<contract::Sent>, Failure>;
    /// Submit a host-managed reply. Requires send permission and this connection's input lease.
    #[operation(exposures = socket_only)]
    async fn submit_reply(
        request: contract::SubmitReply,
    ) -> Result<Payload<contract::ReplySubmitted>, Failure>;
    /// Query OS delivery of an input receipt; this does not prove child processing.
    #[operation(exposures = socket_only)]
    async fn delivery(
        request: contract::Delivery,
    ) -> Result<Payload<terminal_engine::InputDelivery>, Failure>;
    /// Wait without blocking other connections; disconnect cancels this wait.
    #[operation(exposures = socket_only)]
    async fn wait(request: contract::Wait) -> Result<Payload<contract::Snapshot>, Failure>;
    /// Execute ordered input and expectations. Requires host permission and input lease.
    #[operation(exposures = socket_only)]
    async fn interact(
        request: contract::Interact,
    ) -> Result<Payload<contract::Interaction>, Failure>;
    /// Run a bounded workflow on the attached session. Input actions require send permission and this connection's input lease.
    #[operation(exposures = socket_only)]
    async fn workflow(
        request: crate::workflow::Request,
    ) -> Result<Payload<crate::workflow::WorkflowOutput>, Failure>;
    /// Resize this connection's terminal. Requires host permission and input lease.
    #[operation(exposures = socket_only)]
    async fn resize(request: contract::Resize) -> Result<Payload<contract::Snapshot>, Failure>;
    /// Terminate the attached process. Requires host permission and input lease.
    #[operation(exposures = socket_only)]
    async fn terminate(
        request: contract::Terminate,
    ) -> Result<Payload<contract::Terminated>, Failure>;
    /// Begin bounded future command-output capture. Requires document permission, explicit consent, and input lease. Never captures screens.
    #[operation(exposures = socket_only)]
    async fn document_start(
        request: document::Start,
    ) -> Result<Payload<document::CaptureState>, Failure>;
    /// Stop future capture but retain history. Requires document permission and input lease.
    #[operation(exposures = socket_only)]
    async fn document_stop(
        request: contract::Observe,
    ) -> Result<Payload<document::CaptureState>, Failure>;
    /// Stop capture and remove history. Requires document permission and input lease.
    #[operation(exposures = socket_only)]
    async fn document_clear(
        request: contract::Observe,
    ) -> Result<Payload<document::Cleared>, Failure>;
    /// Read bounded command history explicitly. Requires document permission.
    #[operation(exposures = socket_only)]
    async fn document_history(
        request: document::History,
    ) -> Result<Payload<document::HistoryResult>, Failure>;
    /// Search captured output with a case-sensitive literal. Requires document permission.
    #[operation(exposures = socket_only)]
    async fn document_search(
        request: document::Search,
    ) -> Result<Payload<document::SearchResult>, Failure>;
    /// Query a bounded document page. Requires document permission.
    #[operation(exposures = socket_only)]
    async fn document_page(
        request: document::PageRequest,
    ) -> Result<Payload<document::PageResult>, Failure>;
    /// Read a bounded captured-output page. Requires document permission and explicit disclosure consent.
    #[operation(exposures = socket_only)]
    async fn document_output(
        request: document::OutputRequest,
    ) -> Result<Payload<document::OutputResult>, Failure>;
    /// Export bounded metadata or explicitly disclosed output. Never exports screens.
    #[operation(exposures = socket_only)]
    async fn document_export(
        request: document::ExportRequest,
    ) -> Result<Payload<document::ExportResult>, Failure>;
}
