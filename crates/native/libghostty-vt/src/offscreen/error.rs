//! Recovery categories for the native EGL renderer and its consumers.
use std::{error::Error, fmt, io};

/// Recovery categories, independent of native diagnostic wording.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum GpuErrorKind {
    /// The operation is not valid in the current ownership state.
    State,
    /// A caller supplied invalid values or incompatible handles.
    InvalidInput,
    /// Native output is malformed.
    InvalidData,
    /// An extent, representation, or configured resource limit was exceeded.
    LimitExceeded,
    /// This device or backend cannot perform the requested operation.
    Unsupported,
    /// Replace the device group, including borrowed sharing contexts.
    DeviceLost,
    /// Rebuild this renderer before submitting more work.
    RecoveryRequired,
    /// Native or GPU allocation failed.
    OutOfMemory,
    /// No producer frame exists yet; later rendering remains valid.
    NoFrame,
    /// An operating-system operation failed.
    Io(io::ErrorKind),
    /// A native failure without a more specific recovery category.
    Native,
}

/// A native GPU failure with its original diagnostic or Rust error source.
#[derive(Debug)]
pub struct GpuError {
    kind: GpuErrorKind,
    message: String,
    source: Option<Box<dyn Error + Send + Sync>>,
}
impl GpuError {
    /// Construct a category and diagnostic without an underlying error.
    pub fn new(kind: GpuErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            source: None,
        }
    }
    /// Classify recovery without parsing the diagnostic text.
    pub fn kind(&self) -> GpuErrorKind {
        self.kind
    }
    /// Retain a typed Rust error as the diagnostic source.
    pub fn with_source(kind: GpuErrorKind, source: impl Error + Send + Sync + 'static) -> Self {
        Self {
            kind,
            message: source.to_string(),
            source: Some(Box::new(source)),
        }
    }
    pub(super) fn native(operation: &str, code: u32, name: String) -> Self {
        let kind = match code {
            1 => GpuErrorKind::DeviceLost,
            2 => GpuErrorKind::RecoveryRequired,
            3 => GpuErrorKind::OutOfMemory,
            4 => GpuErrorKind::Unsupported,
            5 => GpuErrorKind::InvalidInput,
            6 => GpuErrorKind::LimitExceeded,
            7 => GpuErrorKind::NoFrame,
            8 => GpuErrorKind::State,
            _ => GpuErrorKind::Native,
        };
        Self {
            kind,
            message: format!("{operation}: {name}"),
            source: Some(Box::new(NativeFailure(name))),
        }
    }
}
#[derive(Debug)]
struct NativeFailure(String);
impl fmt::Display for NativeFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl Error for NativeFailure {}
impl fmt::Display for GpuError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}
impl Error for GpuError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.source.as_deref().map(|source| source as _)
    }
}
impl From<&str> for GpuError {
    fn from(message: &str) -> Self {
        Self::new(GpuErrorKind::State, message)
    }
}
impl From<String> for GpuError {
    fn from(message: String) -> Self {
        Self::new(GpuErrorKind::State, message)
    }
}
impl From<io::Error> for GpuError {
    fn from(error: io::Error) -> Self {
        Self::with_source(GpuErrorKind::Io(error.kind()), error)
    }
}
impl From<crate::Error> for GpuError {
    fn from(error: crate::Error) -> Self {
        let kind = match error {
            crate::Error::InvalidValue => GpuErrorKind::InvalidInput,
            crate::Error::OutOfMemory => GpuErrorKind::OutOfMemory,
            crate::Error::LimitExceeded | crate::Error::OutOfSpace { .. } => {
                GpuErrorKind::LimitExceeded
            }
            crate::Error::Unsupported => GpuErrorKind::Unsupported,
            _ => GpuErrorKind::Native,
        };
        Self::with_source(kind, error)
    }
}
impl From<std::collections::TryReserveError> for GpuError {
    fn from(error: std::collections::TryReserveError) -> Self {
        Self::with_source(GpuErrorKind::OutOfMemory, error)
    }
}
