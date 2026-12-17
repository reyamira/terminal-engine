//! Engine failures are application results, never transport failures to retry.
use serde::{Deserialize, Serialize};
use std::io;
use terminal_engine::{Error, ErrorKind};

/// Portable engine category and diagnostics. Unknown categories remain opaque failures.
/// The message is not a machine-readable category or a transport instruction.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EngineFailure {
    category: String,
    io_kind: Option<String>,
    message: String,
}

impl From<Error> for EngineFailure {
    fn from(error: Error) -> Self {
        let category = match error.kind() {
            ErrorKind::State => "state",
            ErrorKind::InvalidInput => "invalid_input",
            ErrorKind::InvalidData => "invalid_data",
            ErrorKind::LimitExceeded => "limit_exceeded",
            ErrorKind::Unsupported => "unsupported",
            ErrorKind::Rejected => "rejected",
            ErrorKind::Io(_) => "io",
            ErrorKind::Native => "native",
            ErrorKind::DeviceLost => "device_lost",
            ErrorKind::RecoveryRequired => "recovery_required",
            ErrorKind::OutOfMemory => "out_of_memory",
            ErrorKind::Timeout => "timeout",
            _ => "engine",
        };
        Self {
            category: category.into(),
            io_kind: match error.kind() {
                ErrorKind::Io(kind) => Some(io_code(kind).into()),
                _ => None,
            },
            message: error.to_string(),
        }
    }
}

impl EngineFailure {
    pub fn into_error(self) -> crate::Error {
        let kind = match self.category.as_str() {
            "state" => ErrorKind::State,
            "invalid_input" => ErrorKind::InvalidInput,
            "invalid_data" => ErrorKind::InvalidData,
            "limit_exceeded" => ErrorKind::LimitExceeded,
            "unsupported" => ErrorKind::Unsupported,
            "rejected" => ErrorKind::Rejected,
            "io" => match self.io_kind.as_deref().and_then(io_kind) {
                Some(kind) => ErrorKind::Io(kind),
                None => return crate::Error::Remote(self.message),
            },
            "native" => ErrorKind::Native,
            "device_lost" => ErrorKind::DeviceLost,
            "recovery_required" => ErrorKind::RecoveryRequired,
            "out_of_memory" => ErrorKind::OutOfMemory,
            "timeout" => ErrorKind::Timeout,
            _ => return crate::Error::Remote(self.message),
        };
        Error::new(kind, self.message).into()
    }

    pub(crate) fn message(self) -> String {
        self.message
    }
}

// These are wire identifiers, not OS error numbers or parsed Display messages.
macro_rules! io_codes {
    ($($kind:ident => $code:literal),* $(,)?) => {
        fn io_code(kind: io::ErrorKind) -> &'static str {
            match kind {
                $(io::ErrorKind::$kind => $code,)*
                _ => "other",
            }
        }
        fn io_kind(code: &str) -> Option<io::ErrorKind> {
            match code {
                $($code => Some(io::ErrorKind::$kind),)*
                _ => None,
            }
        }
    };
}

io_codes! {
    NotFound => "not_found",
    PermissionDenied => "permission_denied",
    ConnectionRefused => "connection_refused",
    ConnectionReset => "connection_reset",
    HostUnreachable => "host_unreachable",
    NetworkUnreachable => "network_unreachable",
    ConnectionAborted => "connection_aborted",
    NotConnected => "not_connected",
    AddrInUse => "addr_in_use",
    AddrNotAvailable => "addr_not_available",
    NetworkDown => "network_down",
    BrokenPipe => "broken_pipe",
    AlreadyExists => "already_exists",
    WouldBlock => "would_block",
    NotADirectory => "not_a_directory",
    IsADirectory => "is_a_directory",
    DirectoryNotEmpty => "directory_not_empty",
    ReadOnlyFilesystem => "read_only_filesystem",
    StaleNetworkFileHandle => "stale_network_file_handle",
    InvalidInput => "invalid_input",
    InvalidData => "invalid_data",
    TimedOut => "timed_out",
    WriteZero => "write_zero",
    StorageFull => "storage_full",
    NotSeekable => "not_seekable",
    QuotaExceeded => "quota_exceeded",
    FileTooLarge => "file_too_large",
    ResourceBusy => "resource_busy",
    ExecutableFileBusy => "executable_file_busy",
    Deadlock => "deadlock",
    CrossesDevices => "crosses_devices",
    TooManyLinks => "too_many_links",
    InvalidFilename => "invalid_filename",
    ArgumentListTooLong => "argument_list_too_long",
    Interrupted => "interrupted",
    Unsupported => "unsupported",
    UnexpectedEof => "unexpected_eof",
    OutOfMemory => "out_of_memory",
    Other => "other",
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn engine_categories_round_trip_without_parsing_diagnostics() {
        for kind in [
            ErrorKind::State,
            ErrorKind::InvalidInput,
            ErrorKind::InvalidData,
            ErrorKind::LimitExceeded,
            ErrorKind::Unsupported,
            ErrorKind::Rejected,
            ErrorKind::Native,
            ErrorKind::DeviceLost,
            ErrorKind::RecoveryRequired,
            ErrorKind::OutOfMemory,
            ErrorKind::Timeout,
            ErrorKind::Io(io::ErrorKind::BrokenPipe),
            ErrorKind::Io(io::ErrorKind::NotConnected),
            ErrorKind::Io(io::ErrorKind::PermissionDenied),
        ] {
            let fault = EngineFailure::from(Error::new(kind, "disconnected: misleading text"));
            let bytes = serde_json::to_vec(&fault).unwrap();
            let fault: EngineFailure = serde_json::from_slice(&bytes).unwrap();
            let crate::Error::Engine(error) = fault.into_error() else {
                panic!("lost engine category");
            };
            assert_eq!(error.kind(), kind);
            assert_eq!(error.to_string(), "disconnected: misleading text");
            for wrap in [
                terminal_engine::automation::Error::Session,
                terminal_engine::automation::Error::Driver,
            ] {
                let error = crate::Error::from(wrap(error.clone()));
                assert!(matches!(error, crate::Error::Engine(error) if error.kind() == kind));
            }
        }
        let unknown: EngineFailure = serde_json::from_str(
            r#"{"category":"future","io_kind":null,"message":"disconnected: opaque"}"#,
        )
        .unwrap();
        assert!(matches!(unknown.into_error(), crate::Error::Remote(_)));
    }
}
