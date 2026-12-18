//! UniFFI bindings. Engine state stays on one dedicated owner thread.
//! Callbacks run synchronously on that thread and must return promptly.
#[cfg(feature = "remote")]
mod artifact;
#[cfg(feature = "remote")]
pub use artifact::*;
#[cfg(feature = "device")]
mod device;
mod inspection;
#[path = "remote/key.rs"]
mod key;
mod local;
mod owner;
mod policies;
pub use key::*;
pub use local::*;
pub use policies::*;
mod records;
mod semantics;
pub use semantics::*;
#[cfg(feature = "remote")]
mod remote;

#[cfg(feature = "device")]
pub use device::*;
#[cfg(feature = "remote")]
pub use remote::*;

pub use records::*;
use std::{
    sync::{Arc, Mutex, mpsc},
    thread::{self, ThreadId},
    time::Instant,
};
use terminal_engine::automation::{Cancel, owner::Owner};

uniffi::setup_scaffolding!();

/// Identify the compiled native API, independently of package or source metadata.
#[uniffi::export]
pub fn native_build_info() -> String {
    let mut features = vec!["local"];
    if cfg!(feature = "remote") {
        features.push("remote");
    }
    if cfg!(feature = "device") {
        features.push("device");
    }
    if cfg!(feature = "directory") {
        features.push("directory");
    }
    serde_json::json!({
        "engine_version": env!("CARGO_PKG_VERSION"),
        "features": features,
    })
    .to_string()
}

type Result<T, E = BindingError> = std::result::Result<T, E>;
type Reply<T> = mpsc::SyncSender<Result<T>>;
type Receipts = Arc<Mutex<Vec<Arc<InputReceipt>>>>;

#[derive(Debug, uniffi::Enum)]
pub enum EngineErrorCategory {
    State,
    InvalidInput,
    InvalidData,
    LimitExceeded,
    Unsupported,
    Rejected,
    Io,
    Native,
    DeviceLost,
    RecoveryRequired,
    OutOfMemory,
    Timeout,
}

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum BindingError {
    #[error("engine: {detail}")]
    Engine {
        category: EngineErrorCategory,
        detail: String,
    },
    #[error("internal error: {detail}")]
    Internal { detail: String },
    #[error("invalid condition: {detail}")]
    InvalidCondition { detail: String },
    #[error("session is closed")]
    Closed,
    #[error("the pending operation limit is reached")]
    Busy,
    #[error("the session request queue is full")]
    Overloaded,
    #[error("wait cancelled")]
    Cancelled,
    #[error("wait timed out")]
    TimedOut,
    #[error("operation already completed")]
    AlreadyCompleted,
    #[error("timeout exceeds the clock range")]
    DeadlineOverflow,
    #[error("pending output requires service before input")]
    PendingOutput,
    #[error("input exceeds the poll byte budget")]
    InputExceedsBudget { limit: u64 },
    #[error("action rejected a stale revision")]
    StaleRevision {
        expected: RevisionGuard,
        actual: RevisionGuard,
    },
    #[error("signal history gap")]
    SignalGap {
        after_revision: u64,
        oldest_revision: u64,
    },
    #[error("event history gap")]
    EventGap { cursor: u64, oldest_sequence: u64 },
    #[error("session calls cannot re-enter an owner callback")]
    ReentrantCall,
}

fn engine(error: terminal_engine::Error) -> BindingError {
    use terminal_engine::ErrorKind;
    let category = match error.kind() {
        ErrorKind::State => EngineErrorCategory::State,
        ErrorKind::InvalidInput => EngineErrorCategory::InvalidInput,
        ErrorKind::InvalidData => EngineErrorCategory::InvalidData,
        ErrorKind::LimitExceeded => EngineErrorCategory::LimitExceeded,
        ErrorKind::Unsupported => EngineErrorCategory::Unsupported,
        ErrorKind::Rejected => EngineErrorCategory::Rejected,
        ErrorKind::Io(_) => EngineErrorCategory::Io,
        ErrorKind::Native => EngineErrorCategory::Native,
        ErrorKind::DeviceLost => EngineErrorCategory::DeviceLost,
        ErrorKind::RecoveryRequired => EngineErrorCategory::RecoveryRequired,
        ErrorKind::OutOfMemory => EngineErrorCategory::OutOfMemory,
        ErrorKind::Timeout => EngineErrorCategory::Timeout,
        _ => return internal(error),
    };
    BindingError::Engine {
        category,
        detail: error.to_string(),
    }
}

fn internal(error: impl std::fmt::Display) -> BindingError {
    BindingError::Internal {
        detail: error.to_string(),
    }
}

/// Native condition syntax and evaluation, shared with Rust and operation hosts.
#[derive(uniffi::Object)]
pub struct Condition {
    native: terminal_engine::automation::Condition,
}

#[uniffi::export]
impl Condition {
    /// Parse the native serde representation. This does not evaluate terminal state.
    #[uniffi::constructor]
    pub fn from_json(json: String) -> Result<Arc<Self>> {
        let native =
            serde_json::from_str(&json).map_err(|error| BindingError::InvalidCondition {
                detail: error.to_string(),
            })?;
        Ok(Arc::new(Self { native }))
    }

    pub fn to_json(&self) -> Result<String> {
        serde_json::to_string(&self.native).map_err(internal)
    }
}

/// Admission only: delivery does not prove that the child processed these bytes.
#[derive(uniffi::Object)]
pub struct InputReceipt {
    native: terminal_engine::InputReceipt,
}

#[uniffi::export]
impl InputReceipt {
    pub fn session_id(&self) -> String {
        self.native.session_id.to_string()
    }

    pub fn start(&self) -> u64 {
        self.native.start
    }

    pub fn end(&self) -> u64 {
        self.native.end
    }
}

#[derive(uniffi::Record)]
pub struct Observation {
    pub session_id: String,
    pub text: String,
    pub revision: u64,
    pub columns: u32,
    pub rows: u32,
    pub alive: bool,
    pub output_drained: bool,
    pub exit_code: Option<i32>,
    /// Child reports are untrusted data, not proof of work or authority.
    pub intelligence: TerminalIntelligence,
    pub output_revision: u64,
    pub signal_revision: u64,
    pub synchronized_output: bool,
    pub synchronization_epoch: u64,
}

#[derive(uniffi::Enum)]
pub enum Event {
    Output { bytes: Vec<u8> },
    Resize { columns: u32, rows: u32 },
    Exit { code: i32 },
    Drained,
}

/// Raw output can contain secrets, including input echoed by the child.
#[uniffi::export(callback_interface)]
pub trait EventListener: Send + Sync {
    fn on_event(&self, sequence: u64, event: Event);
}

#[derive(uniffi::Record)]
pub struct Timing {
    pub iterations: u32,
    pub elapsed_ns: u64,
    pub revision: u64,
}

#[derive(uniffi::Object)]
pub struct WaitOperation {
    cancel: Cancel,
    result: Mutex<Option<mpsc::Receiver<Result<Observation>>>>,
    receipts: Receipts,
    owner: ThreadId,
}

#[uniffi::export]
impl WaitOperation {
    /// Cancellation wakes the owner without acquiring engine state.
    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    /// Consume the result once. Call from a foreign thread, never a callback.
    pub fn result(&self) -> Result<Observation> {
        if thread::current().id() == self.owner {
            return Err(BindingError::ReentrantCall);
        }
        let result = self
            .result
            .lock()
            .map_err(internal)?
            .take()
            .ok_or(BindingError::AlreadyCompleted)?;
        result.recv().map_err(|_| BindingError::Closed)?
    }

    /// Available during execution and after success, timeout, cancellation or failure.
    /// Never retry admitted bytes because a later observation failed.
    pub fn input_receipts(&self) -> Vec<Arc<InputReceipt>> {
        self.receipts.lock().unwrap().clone()
    }
}

impl Drop for WaitOperation {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// Literal process launch settings. Environment values never undergo shell expansion.
#[derive(uniffi::Record)]
pub struct SpawnOptions {
    pub program: String,
    pub arguments: Vec<String>,
    pub columns: u32,
    pub rows: u32,
    pub working_directory: Option<String>,
    pub environment: std::collections::HashMap<String, String>,
    pub inherit_environment: bool,
    #[uniffi(default = None)]
    pub terminal: Option<TerminalSettings>,
    #[uniffi(default = None)]
    pub retention: Option<RetentionSettings>,
    #[uniffi(default = None)]
    pub owner: Option<OwnerSettings>,
    /// Shared bound for pending waits and interactions. Defaults to one.
    #[uniffi(default = None)]
    pub pending_operation_limit: Option<u64>,
}

#[derive(uniffi::Object)]
pub struct Session {
    owner: Arc<Owner<owner::Request>>,
}

#[uniffi::export]
impl Session {
    /// Launch a literal executable with arguments, without shell interpolation.
    #[uniffi::constructor]
    pub fn spawn(
        program: String,
        arguments: Vec<String>,
        columns: u32,
        rows: u32,
        listener: Option<Box<dyn EventListener>>,
    ) -> Result<Arc<Self>> {
        Self::spawn_with_options(
            SpawnOptions {
                program,
                arguments,
                columns,
                rows,
                working_directory: None,
                environment: Default::default(),
                inherit_environment: true,
                terminal: None,
                retention: None,
                owner: None,
                pending_operation_limit: None,
            },
            listener,
        )
    }

    /// Launch with an explicit directory and environment on the owner thread.
    /// Clearing inheritance does not disable the terminal's required PTY environment.
    #[uniffi::constructor]
    pub fn spawn_with_options(
        options: SpawnOptions,
        listener: Option<Box<dyn EventListener>>,
    ) -> Result<Arc<Self>> {
        Ok(Arc::new(Self {
            owner: Arc::new(owner::start(options, listener)?),
        }))
    }

    /// Submit literal bytes once and return admission evidence.
    /// A guard is checked on the owner immediately before input admission.
    pub fn send(&self, bytes: Vec<u8>, guard: Option<RevisionGuard>) -> Result<Arc<InputReceipt>> {
        self.request(|reply| owner::Request::Send(bytes, guard, reply))
    }

    /// Submit a host-generated terminal reply. Only HostManaged sessions accept it.
    /// This does not grant clipboard access or authorize child-reported requests.
    pub fn submit_host_reply(&self, bytes: Vec<u8>) -> Result<()> {
        self.request(|reply| owner::Request::HostReply(bytes, reply))
    }

    /// Report applied terminal policies, retention, scheduling and operation admission.
    pub fn effective_configuration(&self) -> Result<EffectiveConfiguration> {
        let (terminal, retention, pending_operation_limit) =
            self.request(owner::Request::Configuration)?;
        Ok(EffectiveConfiguration {
            terminal,
            retention,
            owner: self.owner.config().into(),
            pending_operation_limit,
        })
    }

    /// Inspect OS delivery, not child processing or response causality.
    pub fn input_delivery(&self, receipt: Arc<InputReceipt>) -> Result<InputDelivery> {
        self.request(|reply| owner::Request::Delivery(receipt.native, reply))
    }

    /// Paste through native terminal encoding, including bracketed-paste mode.
    /// A guard is checked before admission. Success does not prove child processing.
    pub fn paste(&self, bytes: Vec<u8>, guard: Option<RevisionGuard>) -> Result<()> {
        self.request(|reply| owner::Request::Paste(bytes, guard, reply))
    }

    /// Report host focus using the child's negotiated terminal mode.
    pub fn focus(&self, focused: bool) -> Result<()> {
        self.request(|reply| owner::Request::Focus(focused, reply))
    }

    pub fn wait(&self, condition: Arc<Condition>, timeout_ms: u32) -> Result<Arc<WaitOperation>> {
        self.request(|reply| owner::Request::Wait(condition.native.clone(), timeout_ms, reply))
    }

    /// Send once, then wait with native post-input freshness rules.
    /// Accepted chunks remain available through the returned operation's receipts.
    pub fn interact(
        &self,
        bytes: Vec<u8>,
        condition: Arc<Condition>,
        timeout_ms: u32,
        guard: Option<RevisionGuard>,
    ) -> Result<Arc<WaitOperation>> {
        self.request(|reply| {
            owner::Request::Interact(bytes, condition.native.clone(), timeout_ms, guard, reply)
        })
    }

    pub fn observe(&self) -> Result<Observation> {
        self.request(owner::Request::Observe)
    }

    pub fn resize(&self, columns: u32, rows: u32) -> Result<()> {
        self.request(|reply| owner::Request::Resize(columns, rows, reply))
    }

    pub fn wait_text(&self, text: String, timeout_ms: u32) -> Result<Arc<WaitOperation>> {
        self.request(|reply| {
            owner::Request::Wait(
                terminal_engine::automation::Condition::VisibleText(text),
                timeout_ms,
                reply,
            )
        })
    }

    /// Exit includes EOF: the final output remains available for observation.
    pub fn wait_exit(&self, timeout_ms: u32) -> Result<Arc<WaitOperation>> {
        self.request(|reply| {
            owner::Request::Wait(
                terminal_engine::automation::Condition::Exited,
                timeout_ms,
                reply,
            )
        })
    }

    pub fn revision(&self) -> Result<u64> {
        self.request(owner::Request::Revision)
    }

    /// Same request/channel/owner path as Python revision(), without the FFI loop.
    pub fn benchmark_revision(&self, iterations: u32) -> Result<Timing> {
        let started = Instant::now();
        let mut revision = 0;
        for _ in 0..iterations {
            revision = self.revision()?;
        }
        Ok(Timing {
            iterations,
            elapsed_ns: started.elapsed().as_nanos() as u64,
            revision,
        })
    }

    /// Join the owner after it drops the scheduler and owned child transport.
    pub fn shutdown(&self) -> Result<()> {
        if self.owner.is_current() {
            return Err(BindingError::ReentrantCall);
        }
        self.owner
            .shutdown()
            .map_err(|_| internal("owner thread panicked"))
    }
}

impl Session {
    fn request<T>(&self, request: impl FnOnce(Reply<T>) -> owner::Request) -> Result<T> {
        if self.owner.is_current() {
            return Err(BindingError::ReentrantCall);
        }
        let (reply, result) = mpsc::sync_channel(1);
        self.owner
            .send(request(reply))
            .map_err(|error| match error {
                mpsc::TrySendError::Full(_) => BindingError::Overloaded,
                mpsc::TrySendError::Disconnected(_) => BindingError::Closed,
            })?;
        result.recv().map_err(|_| BindingError::Closed)?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wait_results_are_consumed_once_after_cancellation_timeout_and_shutdown() {
        let session = Session::spawn("/bin/cat".into(), vec![], 80, 24, None).unwrap();
        let cancelled = session.wait_text("never emitted".into(), 10_000).unwrap();
        cancelled.cancel();
        assert!(matches!(cancelled.result(), Err(BindingError::Cancelled)));
        assert!(matches!(
            cancelled.result(),
            Err(BindingError::AlreadyCompleted)
        ));

        let timed_out = session.wait_exit(0).unwrap();
        assert!(matches!(timed_out.result(), Err(BindingError::TimedOut)));
        assert!(matches!(
            timed_out.result(),
            Err(BindingError::AlreadyCompleted)
        ));

        let stopped = session.wait_exit(10_000).unwrap();
        session.shutdown().unwrap();
        assert!(matches!(stopped.result(), Err(BindingError::Closed)));
        assert!(matches!(
            stopped.result(),
            Err(BindingError::AlreadyCompleted)
        ));
    }

    fn configured_options() -> SpawnOptions {
        SpawnOptions {
            program: "/bin/cat".into(),
            arguments: Vec::new(),
            columns: 80,
            rows: 24,
            working_directory: None,
            environment: Default::default(),
            inherit_environment: true,
            terminal: None,
            retention: None,
            owner: None,
            pending_operation_limit: Some(2),
        }
    }

    #[test]
    fn bounded_pending_operations_cancel_independently_and_reject_input_atomically() {
        let session = Session::spawn_with_options(configured_options(), None).unwrap();
        let first = session.wait_text("first-missing".into(), 10_000).unwrap();
        let second = session.wait_text("second-missing".into(), 10_000).unwrap();
        let condition = Condition::from_json(r#"{"visible_text":"once"}"#.into()).unwrap();
        assert!(matches!(
            session.interact(
                b"must-not-arrive\r".to_vec(),
                condition.clone(),
                10_000,
                None
            ),
            Err(BindingError::Busy)
        ));
        first.cancel();
        assert!(matches!(first.result(), Err(BindingError::Cancelled)));
        let interaction = session
            .interact(b"once\r".to_vec(), condition, 10_000, None)
            .unwrap();
        assert!(interaction.result().unwrap().text.contains("once"));
        let receipts = interaction.input_receipts();
        assert_eq!(receipts.first().unwrap().start(), 0);
        assert_eq!(receipts.last().unwrap().end(), 5);
        assert_eq!(
            session
                .effective_configuration()
                .unwrap()
                .pending_operation_limit,
            2
        );
        session.shutdown().unwrap();
        assert!(matches!(second.result(), Err(BindingError::Closed)));
    }

    #[test]
    fn effective_policies_follow_live_retention_without_granting_capture_or_replies() {
        let mut options = configured_options();
        options.terminal = Some(TerminalSettings {
            semantic_capture: SemanticCapture::Disabled,
            title_report_enabled: false,
            clipboard_write_max_bytes: 17,
            ..TerminalSettings::default()
        });
        options.retention = Some(RetentionSettings {
            command_capacity: 0,
            prompt_capacity: 1,
            signal_capacity: 2,
            timeline_capacity: 3,
        });
        options.owner = Some(OwnerSettings {
            mailbox_capacity: 8,
            requests_per_turn: 3,
            request_time_budget_ms: 0,
        });
        let session = Session::spawn_with_options(options, None).unwrap();
        let effective = session.effective_configuration().unwrap();
        assert_eq!(
            effective.terminal.semantic_capture,
            SemanticCapture::Disabled
        );
        assert!(!effective.terminal.title_report_enabled);
        assert!(!effective.terminal.clipboard_write);
        assert_eq!(effective.terminal.clipboard_write_max_bytes, 17);
        assert_eq!(effective.retention.command_capacity, 0);
        assert_eq!(effective.retention.prompt_capacity, 1);
        assert_eq!(effective.retention.signal_capacity, 2);
        assert_eq!(effective.retention.timeline_capacity, 3);
        assert_eq!(effective.owner.mailbox_capacity, 8);
        assert_eq!(effective.owner.requests_per_turn, 3);
        assert_eq!(effective.owner.request_time_budget_ms, 0);
        assert!(session.submit_host_reply(b"denied\r".to_vec()).is_err());
        assert_eq!(session.set_semantic_timeline_capacity(5000).unwrap(), 5000);
        assert_eq!(
            session
                .effective_configuration()
                .unwrap()
                .retention
                .timeline_capacity,
            5000
        );
        session.shutdown().unwrap();

        let mut options = configured_options();
        options.terminal = Some(TerminalSettings {
            reply_policy: ReplyPolicy::HostManaged,
            ..TerminalSettings::default()
        });
        let session = Session::spawn_with_options(options, None).unwrap();
        session.submit_host_reply(b"host-reply\r".to_vec()).unwrap();
        assert!(
            session
                .wait_text("host-reply".into(), 1000)
                .unwrap()
                .result()
                .unwrap()
                .text
                .contains("host-reply")
        );
        session.shutdown().unwrap();
    }

    #[test]
    fn invalid_policy_values_fail_before_starting_a_child() {
        let mut options = configured_options();
        options.pending_operation_limit = Some(0);
        assert!(Session::spawn_with_options(options, None).is_err());
        let mut options = configured_options();
        options.owner = Some(OwnerSettings {
            mailbox_capacity: 0,
            ..OwnerSettings::default()
        });
        assert!(Session::spawn_with_options(options, None).is_err());
        let mut options = configured_options();
        options.terminal = Some(TerminalSettings {
            semantic_capture: SemanticCapture::Full,
            ..TerminalSettings::default()
        });
        assert!(Session::spawn_with_options(options, None).is_err());
    }
}
