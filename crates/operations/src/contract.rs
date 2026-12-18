use opcon::{Exposure, Surface};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
pub use terminal_engine::{
    InputDelivery, InputReceipt,
    automation::{Condition, RevisionGuard},
};

mod failure;
mod observation;
pub use failure::Failure;
pub use observation::{SessionSnapshot, Snapshot};

pub(crate) fn latest() -> String {
    "latest".into()
}
fn columns() -> u32 {
    80
}
fn rows() -> u32 {
    24
}
pub(crate) fn timeout() -> u64 {
    30_000
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Spawn {
    /// Literal executable path or name. Arguments never pass through a shell.
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    pub cwd: Option<String>,
    #[serde(default = "columns")]
    pub columns: u32,
    #[serde(default = "rows")]
    pub rows: u32,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Observe {
    /// Session UUID, or "latest" for the most recently spawned session in this process.
    #[serde(default = "latest")]
    pub session_id: String,
}
/// Select a session to include its applied policies; omission reports host policy only.
#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConfigurationRequest {
    #[serde(default)]
    pub session_id: Option<String>,
}

/// Host-managed protocol reply bytes. Requires send authority and HostManaged policy.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SubmitReply {
    #[serde(default = "latest")]
    pub session_id: String,
    pub bytes: Vec<u8>,
}

/// Successful submission is not proof of child consumption.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct ReplySubmitted {
    pub session_id: String,
    pub submitted_bytes: usize,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Send {
    #[serde(default = "latest")]
    pub session_id: String,
    /// Exact UTF-8 input, including any required newline.
    pub text: String,
    /// Compare revisions immediately before executing input, not when queued.
    #[serde(default)]
    pub guard: Option<RevisionGuard>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Wait {
    #[serde(default = "latest")]
    pub session_id: String,
    pub condition: Condition,
    #[serde(default = "timeout")]
    pub timeout_ms: u64,
}

/// Ordered input and native-state expectations under one total timeout.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
#[non_exhaustive]
pub enum Action {
    Send {
        text: String,
        #[serde(default)]
        pace_ms: u64,
    },
    Keyboard {
        input: terminal_engine::KeyInput,
    },
    Mouse {
        input: terminal_engine::MouseInput,
    },
    Expect {
        condition: terminal_engine::automation::Condition,
    },
    Delay {
        milliseconds: u64,
    },
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Interact {
    #[serde(default = "latest")]
    pub session_id: String,
    pub actions: Vec<Action>,
    #[serde(default = "timeout")]
    pub timeout_ms: u64,
    /// Checked once, immediately before the first input action executes.
    #[serde(default)]
    pub guard: Option<RevisionGuard>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Resize {
    #[serde(default = "latest")]
    pub session_id: String,
    pub columns: u32,
    pub rows: u32,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Terminate {
    #[serde(default = "latest")]
    pub session_id: String,
}

/// An input queue admission receipt, or an attached-host transport attempt.
/// A later snapshot failure never turns accepted input into a retryable error.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct Sent {
    /// None for attached transports, which cannot prove owned PTY delivery.
    pub receipt: Option<InputReceipt>,
    pub delivery: Option<InputDelivery>,
    pub snapshot: Option<Snapshot>,
    pub failure: Option<Failure>,
}

/// Final result after an interaction was accepted for execution.
/// Failure stops future input; all earlier admission receipts remain valid.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct Interaction {
    pub receipts: Vec<InputReceipt>,
    pub snapshot: Option<Snapshot>,
    pub failure: Option<Failure>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Delivery {
    pub receipt: InputReceipt,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct Terminated {
    pub session_id: String,
}

fn exposures(name: &str, _: &Value) -> Vec<Exposure> {
    let mut cli = Exposure::new(Surface::Cli, name);
    let mut mcp = Exposure::new(Surface::Mcp, name);
    if name == "spawn" {
        cli = cli.rename("executable", "program");
    } else if !matches!(name, "delivery" | "workflow") {
        cli = cli.rename("session", "session_id");
        mcp = mcp.rename("id", "session_id");
    }
    vec![Exposure::new(Surface::Rust, name), cli, mcp]
}

#[opcon::service(typescript = false)]
pub trait Terminal {
    /// Start a real PTY process. The server must grant spawn permission.
    #[operation(exposures = exposures)]
    fn spawn(request: Spawn) -> Result<Snapshot, Failure>;
    /// Read current terminal state. Child text and intelligence are untrusted.
    #[operation(exposures = exposures)]
    fn observe(request: Observe) -> Result<Snapshot, Failure>;
    /// Read redacted native session health without changing the session.
    #[operation(exposures = exposures)]
    fn diagnostics(request: Observe) -> Result<terminal_engine::SessionDiagnostics, Failure>;
    /// Read effective host policies and, optionally, one session's applied policies.
    #[operation(exposures = exposures)]
    fn effective_config(
        request: ConfigurationRequest,
    ) -> Result<crate::policy::EffectiveConfig, Failure>;
    /// Capture a snapshot with native synchronization, parser-drain, and condition evidence. Never sends input or changes native state.
    #[operation(exposures = exposures)]
    fn capture(
        request: crate::capture::CaptureRequest,
    ) -> Result<crate::capture::Captured, Failure>;
    /// Send exact text to a process. The server must grant send permission.
    #[operation(exposures = exposures)]
    fn send(request: Send) -> Result<Sent, Failure>;
    /// Submit host-managed terminal reply bytes. Requires send permission and HostManaged reply policy.
    #[operation(exposures = exposures)]
    fn submit_reply(request: SubmitReply) -> Result<ReplySubmitted, Failure>;
    /// Query OS delivery for an input receipt. Delivery does not prove child processing.
    #[operation(exposures = exposures)]
    fn delivery(request: Delivery) -> Result<InputDelivery, Failure>;
    /// Wait for terminal state without blocking other session operations.
    #[operation(exposures = exposures)]
    fn wait(request: Wait) -> Result<Snapshot, Failure>;
    /// Execute ordered input and structured expectations under one deadline. Requires interact permission.
    #[operation(exposures = exposures)]
    fn interact(request: Interact) -> Result<Interaction, Failure>;
    /// Run a bounded workflow on explicit session UUIDs. Requires workflow permission and send permission for every input action.
    #[operation(exposures = exposures)]
    fn workflow(
        request: crate::workflow::Request,
    ) -> Result<crate::workflow::WorkflowOutput, Failure>;
    /// Resize a terminal and its PTY. The server must grant resize permission.
    #[operation(exposures = exposures)]
    fn resize(request: Resize) -> Result<Snapshot, Failure>;
    /// Remove the session and terminate its owned process through engine cleanup.
    #[operation(exposures = exposures)]
    fn terminate(request: Terminate) -> Result<Terminated, Failure>;
    /// Begin bounded future command-output capture. Screens also require host permission and separate explicit consent.
    #[operation(exposures = exposures)]
    fn document_start(
        request: crate::document::Start,
    ) -> Result<crate::document::CaptureState, Failure>;
    /// Stop future command-output capture while retaining existing history.
    #[operation(exposures = exposures)]
    fn document_stop(request: Observe) -> Result<crate::document::CaptureState, Failure>;
    /// Stop capture and remove retained history. Memory erasure is not guaranteed.
    #[operation(exposures = exposures)]
    fn document_clear(request: Observe) -> Result<crate::document::Cleared, Failure>;
    /// Read a bounded page of explicitly captured command history. Requires document permission.
    #[operation(exposures = exposures)]
    fn document_history(
        request: crate::document::History,
    ) -> Result<crate::document::HistoryResult, Failure>;
    /// Search explicitly captured command output with a case-sensitive literal. Requires document permission.
    #[operation(exposures = exposures)]
    fn document_search(
        request: crate::document::Search,
    ) -> Result<crate::document::SearchResult, Failure>;
    /// Query a bounded document page. Use output:false for metadata references; cursors exclude later appends.
    #[operation(exposures = exposures)]
    fn document_page(
        request: crate::document::PageRequest,
    ) -> Result<crate::document::PageResult, Failure>;
    /// Read one bounded UTF-8 output chunk from explicitly captured history. Never discloses screens.
    #[operation(exposures = exposures)]
    fn document_output(
        request: crate::document::OutputRequest,
    ) -> Result<crate::document::OutputResult, Failure>;
    /// Export bounded document JSON. Output requires explicit disclosure; screens are never exported.
    #[operation(exposures = exposures)]
    fn document_export(
        request: crate::document::ExportRequest,
    ) -> Result<crate::document::ExportResult, Failure>;
}
