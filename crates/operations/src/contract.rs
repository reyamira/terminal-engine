use opcon::{ContractError, Exposure, JsonValue, Surface};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct Failure {
    pub code: String,
    pub message: String,
}

impl Failure {
    pub(crate) fn new(code: &str, message: impl ToString) -> Self {
        Self {
            code: code.into(),
            message: message.to_string(),
        }
    }
}

impl From<ContractError> for Failure {
    fn from(error: ContractError) -> Self {
        Self {
            code: error.code,
            message: error.message,
        }
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.code, self.message)
    }
}
impl std::error::Error for Failure {}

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

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Send {
    #[serde(default = "latest")]
    pub session_id: String,
    /// Exact UTF-8 input, including any required newline.
    pub text: String,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Condition {
    VisibleText {
        text: String,
    },
    Idle {
        milliseconds: u64,
    },
    Exited,
    RevisionChanged {
        after: u64,
    },
    Prompt,
    /// Evaluate the engine's structured, composable condition without text heuristics.
    Structured {
        condition: terminal_engine::automation::Condition,
    },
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

impl From<Condition> for terminal_engine::automation::Condition {
    fn from(condition: Condition) -> Self {
        match condition {
            Condition::VisibleText { text } => Self::VisibleText(text),
            Condition::Idle { milliseconds } => {
                Self::Idle(std::time::Duration::from_millis(milliseconds))
            }
            Condition::Exited => Self::Exited,
            Condition::RevisionChanged { after } => Self::RevisionChanged(after),
            Condition::Prompt => Self::Prompt,
            Condition::Structured { condition } => condition,
        }
    }
}

/// Ordered input and native-state expectations under one total timeout.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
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

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct Snapshot {
    pub session: JsonValue,
    pub visible_text: String,
    pub intelligence: JsonValue,
    pub output_drained: bool,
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
    } else {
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
    /// Capture a snapshot with native synchronization, parser-drain, and condition evidence. Never sends input or changes native state.
    #[operation(exposures = exposures)]
    fn capture(
        request: crate::capture::CaptureRequest,
    ) -> Result<crate::capture::Captured, Failure>;
    /// Send exact text to a process. The server must grant send permission.
    #[operation(exposures = exposures)]
    fn send(request: Send) -> Result<Snapshot, Failure>;
    /// Wait for terminal state without blocking other session operations.
    #[operation(exposures = exposures)]
    fn wait(request: Wait) -> Result<Snapshot, Failure>;
    /// Execute ordered input and structured expectations under one deadline. Requires interact permission.
    #[operation(exposures = exposures)]
    fn interact(request: Interact) -> Result<Snapshot, Failure>;
    /// Resize a terminal and its PTY. The server must grant resize permission.
    #[operation(exposures = exposures)]
    fn resize(request: Resize) -> Result<Snapshot, Failure>;
    /// Remove the session and terminate its owned process through engine cleanup.
    #[operation(exposures = exposures)]
    fn terminate(request: Terminate) -> Result<Terminated, Failure>;
}
