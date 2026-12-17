use napi::{Error, Status};
use terminal_engine_bindings::{BindingError, EngineErrorCategory};

pub fn invalid(message: impl AsRef<str>) -> Error {
    Error::new(
        Status::InvalidArg,
        format!("INVALID_INPUT: {}", message.as_ref()),
    )
}

pub fn binding(error: BindingError) -> Error {
    use BindingError::*;
    let code = match &error {
        Engine { category, .. } => match category {
            EngineErrorCategory::State => "ENGINE_STATE",
            EngineErrorCategory::InvalidInput => "INVALID_INPUT",
            EngineErrorCategory::InvalidData => "INVALID_DATA",
            EngineErrorCategory::LimitExceeded => "LIMIT_EXCEEDED",
            EngineErrorCategory::Unsupported => "UNSUPPORTED",
            EngineErrorCategory::Rejected => "REJECTED",
            EngineErrorCategory::Io => "IO",
            EngineErrorCategory::Native => "NATIVE",
            EngineErrorCategory::DeviceLost => "DEVICE_LOST",
            EngineErrorCategory::RecoveryRequired => "RECOVERY_REQUIRED",
            EngineErrorCategory::OutOfMemory => "OUT_OF_MEMORY",
            EngineErrorCategory::Timeout => "TIMED_OUT",
        },
        Internal { .. } => "INTERNAL",
        InvalidCondition { .. } => "INVALID_CONDITION",
        Closed => "CLOSED",
        Busy => "BUSY",
        Overloaded => "OVERLOADED",
        Cancelled => "CANCELLED",
        TimedOut => "TIMED_OUT",
        AlreadyCompleted => "ALREADY_COMPLETED",
        DeadlineOverflow => "DEADLINE_OVERFLOW",
        PendingOutput => "PENDING_OUTPUT",
        InputExceedsBudget { .. } => "INPUT_EXCEEDS_BUDGET",
        StaleRevision { .. } => "STALE_REVISION",
        SignalGap { .. } => "SIGNAL_GAP",
        EventGap { .. } => "EVENT_GAP",
        ReentrantCall => "REENTRANT_CALL",
    };
    Error::new(Status::GenericFailure, format!("{code}: {error}"))
}

pub async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> napi::Result<T> + Send + 'static,
) -> napi::Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| Error::new(Status::GenericFailure, format!("INTERNAL: {error}")))?
}
