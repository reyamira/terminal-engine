use opcon::ContractError;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use terminal_engine::{
    ErrorKind,
    automation::{
        self,
        workflow::{WorkflowError, WorkflowErrorCode},
    },
};

// Keep Rust guidance on the impl: Schemars includes type and field docs in
// the signed-off operation fingerprints used by existing pinned clients.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct Failure {
    pub code: String,
    pub message: String,
}

/// Shared failure payload for typed operations and their projected surfaces.
///
/// Match `code`, not `message`, and handle unknown codes. Codes remain specific
/// to the operation; workflow timeouts use `timeout`, while waits use `timed_out`.
/// A failure does not prove that earlier input was not delivered. Keep admission
/// receipts and query delivery before deciding whether input can be repeated.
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

impl From<terminal_engine::Error> for Failure {
    fn from(error: terminal_engine::Error) -> Self {
        let code = match error.kind() {
            ErrorKind::State => "invalid_state",
            ErrorKind::InvalidInput => "invalid_input",
            ErrorKind::InvalidData => "invalid_data",
            ErrorKind::LimitExceeded => "limit_exceeded",
            ErrorKind::Unsupported => "unsupported",
            ErrorKind::Rejected => "rejected",
            ErrorKind::Io(std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::NotConnected) => {
                "input_closed"
            }
            ErrorKind::Io(_) => "io",
            ErrorKind::Native => "native",
            ErrorKind::DeviceLost => "device_lost",
            ErrorKind::RecoveryRequired => "recovery_required",
            ErrorKind::OutOfMemory => "out_of_memory",
            ErrorKind::Timeout => "timeout",
            _ => "engine",
        };
        Self::new(code, error)
    }
}

impl From<automation::Error> for Failure {
    fn from(error: automation::Error) -> Self {
        let code = match error {
            automation::Error::Cancelled => "cancelled",
            automation::Error::TimedOut => "timed_out",
            automation::Error::MissingSession(_) => "missing_session",
            automation::Error::EventGap { .. } => "event_gap",
            automation::Error::SignalGap { .. } => "signal_gap",
            automation::Error::StaleRevision { .. } => "stale_revision",
            automation::Error::PendingOutput => "pending_output",
            automation::Error::AlreadyCompleted => "already_completed",
            automation::Error::DeadlineOverflow => "deadline_overflow",
            automation::Error::InputExceedsBudget { .. } => "input_exceeds_budget",
            automation::Error::Session(error) | automation::Error::Driver(error) => {
                return Self::from(error);
            }
            _ => "automation_error",
        };
        Self::new(code, error)
    }
}

impl From<WorkflowError> for Failure {
    fn from(error: WorkflowError) -> Self {
        let code = match error.code {
            WorkflowErrorCode::InvalidSpec => "invalid_workflow",
            WorkflowErrorCode::MissingSession => "missing_session",
            WorkflowErrorCode::Cancelled => "cancelled",
            WorkflowErrorCode::TimedOut => "timeout",
            WorkflowErrorCode::AlreadyCompleted => "already_completed",
            WorkflowErrorCode::DeadlineOverflow => "invalid_timeout",
            WorkflowErrorCode::Session => "session_error",
            WorkflowErrorCode::StaleRevision => "stale_revision",
            WorkflowErrorCode::SignalGap => "signal_gap",
            WorkflowErrorCode::EventGap => "event_gap",
            WorkflowErrorCode::Driver => "driver_error",
            WorkflowErrorCode::OutputLimit => "output_limit",
            WorkflowErrorCode::DependencyFailed => "dependency_failed",
            WorkflowErrorCode::BranchNotSelected => "branch_not_selected",
            _ => "workflow_error",
        };
        Self::new(code, error)
    }
}

#[cfg(feature = "remote")]
impl From<terminal_engine_remote::Error> for Failure {
    fn from(error: terminal_engine_remote::Error) -> Self {
        use terminal_engine_remote::Error;
        let code = match error {
            Error::Denied => "permission_denied",
            Error::Invalid(_) => "invalid_arguments",
            Error::Disconnected(_) => "disconnected",
            Error::Uncertain(_) => "uncertain",
            Error::Busy | Error::WriterOwned => "busy",
            Error::Io(_) => "io_error",
            Error::Remote(_) => "remote_error",
            Error::Engine(error) => return Self::from(error),
            _ => "remote_error",
        };
        Self::new(code, error)
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.code, self.message)
    }
}
impl std::error::Error for Failure {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_transport_errors_preserve_input_safety_categories() {
        for (kind, code) in [
            (ErrorKind::Rejected, "rejected"),
            (ErrorKind::Unsupported, "unsupported"),
            (ErrorKind::DeviceLost, "device_lost"),
            (ErrorKind::RecoveryRequired, "recovery_required"),
            (ErrorKind::OutOfMemory, "out_of_memory"),
            (ErrorKind::Timeout, "timeout"),
            (
                ErrorKind::Io(std::io::ErrorKind::BrokenPipe),
                "input_closed",
            ),
            (
                ErrorKind::Io(std::io::ErrorKind::NotConnected),
                "input_closed",
            ),
        ] {
            for wrap in [automation::Error::Session, automation::Error::Driver] {
                let error = wrap(terminal_engine::Error::new(kind, "transport diagnostic"));
                let failure = Failure::from(error);
                assert_eq!(failure.code, code);
                assert_eq!(failure.message, "transport diagnostic");
                #[cfg(feature = "remote")]
                {
                    let failure = Failure::from(terminal_engine_remote::Error::Engine(
                        terminal_engine::Error::new(kind, "transport diagnostic"),
                    ));
                    assert_eq!(failure.code, code);
                    assert_eq!(failure.message, "transport diagnostic");
                }
            }
        }
    }

    #[cfg(feature = "remote")]
    #[test]
    fn remote_input_failures_keep_actionable_categories() {
        let failure = Failure::from(terminal_engine_remote::Error::Uncertain(
            "input receipt".into(),
        ));
        assert_eq!(failure.code, "uncertain");
        let failure = Failure::from(terminal_engine_remote::Error::WriterOwned);
        assert_eq!(failure.code, "busy");
    }
}
