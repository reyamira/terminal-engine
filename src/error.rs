//! Common failures of terminal operations. Use `kind` rather than parsing display text.
use std::{fmt, io, sync::Arc};

/// Stable categories shared by sessions, views, scheduling and recording.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ErrorKind {
    /// The requested operation is not valid in the current state.
    State,
    InvalidInput,
    InvalidData,
    LimitExceeded,
    Unsupported,
    Rejected,
    Io(io::ErrorKind),
    Native,
    /// Replace the lost device and all resources that belong to it.
    DeviceLost,
    /// Rebuild failed renderer state before submitting more work.
    RecoveryRequired,
    /// Native or GPU allocation failed; reduce resource use before retrying.
    OutOfMemory,
    /// The operation did not complete before its deadline.
    Timeout,
}

/// Cloneable because one failure can reach both the owner and a waiting consumer.
#[derive(Clone, Debug)]
pub struct Error {
    kind: ErrorKind,
    message: String,
    source: Option<Arc<dyn std::error::Error + Send + Sync>>,
}

impl Error {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            source: None,
        }
    }

    /// Retain the original failure for diagnostics and typed source inspection.
    pub fn with_source(
        kind: ErrorKind,
        source: impl std::error::Error + Send + Sync + 'static,
    ) -> Self {
        Self {
            kind,
            message: source.to_string(),
            source: Some(Arc::new(source)),
        }
    }

    pub fn kind(&self) -> ErrorKind {
        self.kind
    }
    #[cfg(feature = "session")]
    pub(crate) fn heap_capacity_bytes(&self) -> usize {
        self.message.capacity()
    }

    #[cfg(feature = "session")]
    pub(crate) fn invalid(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::InvalidInput, message)
    }

    #[cfg(feature = "session")]
    pub(crate) fn data(error: impl fmt::Display) -> Self {
        Self::new(ErrorKind::InvalidData, error.to_string())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source.as_deref().map(|source| source as _)
    }
}

// Source identity does not change the public category and diagnostic.
impl PartialEq for Error {
    fn eq(&self, other: &Self) -> bool {
        self.kind == other.kind && self.message == other.message
    }
}
impl Eq for Error {}

impl From<String> for Error {
    fn from(message: String) -> Self {
        Self::new(ErrorKind::State, message)
    }
}
impl From<&str> for Error {
    fn from(message: &str) -> Self {
        Self::new(ErrorKind::State, message)
    }
}
impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::with_source(ErrorKind::Io(error.kind()), error)
    }
}
impl From<std::collections::TryReserveError> for Error {
    fn from(error: std::collections::TryReserveError) -> Self {
        Self::with_source(ErrorKind::LimitExceeded, error)
    }
}
impl From<std::string::FromUtf8Error> for Error {
    fn from(error: std::string::FromUtf8Error) -> Self {
        Self::with_source(ErrorKind::InvalidData, error)
    }
}
#[cfg(feature = "session")]
impl From<serde_json::Error> for Error {
    fn from(error: serde_json::Error) -> Self {
        let kind = error
            .io_error_kind()
            .map_or(ErrorKind::InvalidData, ErrorKind::Io);
        Self::with_source(kind, error)
    }
}
#[cfg(feature = "session")]
impl From<libghostty_vt::Error> for Error {
    fn from(error: libghostty_vt::Error) -> Self {
        use libghostty_vt::Error as Native;
        let kind = match error {
            Native::InvalidValue => ErrorKind::InvalidInput,
            Native::LimitExceeded | Native::OutOfSpace { .. } => ErrorKind::LimitExceeded,
            Native::OutOfMemory => ErrorKind::OutOfMemory,
            Native::Rejected => ErrorKind::Rejected,
            Native::Unsupported => ErrorKind::Unsupported,
            _ => ErrorKind::Native,
        };
        Self::with_source(kind, error)
    }
}

#[cfg(feature = "native-offscreen")]
impl From<libghostty_vt::offscreen::GpuError> for Error {
    fn from(error: libghostty_vt::offscreen::GpuError) -> Self {
        use libghostty_vt::offscreen::GpuErrorKind as Gpu;
        let kind = match error.kind() {
            Gpu::State | Gpu::NoFrame => ErrorKind::State,
            Gpu::InvalidInput => ErrorKind::InvalidInput,
            Gpu::InvalidData => ErrorKind::InvalidData,
            Gpu::LimitExceeded => ErrorKind::LimitExceeded,
            Gpu::Unsupported => ErrorKind::Unsupported,
            Gpu::DeviceLost => ErrorKind::DeviceLost,
            Gpu::RecoveryRequired => ErrorKind::RecoveryRequired,
            Gpu::OutOfMemory => ErrorKind::OutOfMemory,
            Gpu::Io(kind) => ErrorKind::Io(kind),
            _ => ErrorKind::Native,
        };
        Self::with_source(kind, error)
    }
}

#[cfg(all(feature = "vulkan-interop", target_os = "linux"))]
impl From<render_interop::Error> for Error {
    fn from(error: render_interop::Error) -> Self {
        use render_interop::ErrorKind as Gpu;
        let kind = match error.kind() {
            Gpu::State => ErrorKind::State,
            Gpu::InvalidInput => ErrorKind::InvalidInput,
            Gpu::LimitExceeded => ErrorKind::LimitExceeded,
            Gpu::Unsupported => ErrorKind::Unsupported,
            Gpu::DeviceLost => ErrorKind::DeviceLost,
            Gpu::RecoveryRequired => ErrorKind::RecoveryRequired,
            Gpu::OutOfMemory => ErrorKind::OutOfMemory,
            Gpu::Timeout => ErrorKind::Timeout,
            Gpu::Io(kind) => ErrorKind::Io(kind),
            _ => ErrorKind::Native,
        };
        Self::with_source(kind, error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::error::Error as _;

    #[test]
    fn cloned_error_retains_os_source() {
        let error = Error::from(io::Error::from_raw_os_error(13)).clone();
        assert_eq!(error.kind(), ErrorKind::Io(io::ErrorKind::PermissionDenied));
        assert_eq!(
            error
                .source()
                .unwrap()
                .downcast_ref::<io::Error>()
                .unwrap()
                .raw_os_error(),
            Some(13)
        );
    }
}
