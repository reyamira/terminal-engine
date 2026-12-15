//! Common failures of terminal operations. Use `kind` rather than parsing display text.
use std::{fmt, io};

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
}

/// Cloneable because one failure can reach both the owner and a waiting consumer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    kind: ErrorKind,
    message: String,
}

impl Error {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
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

    #[cfg(feature = "recording")]
    pub(crate) fn data(error: impl fmt::Display) -> Self {
        Self::new(ErrorKind::InvalidData, error.to_string())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for Error {}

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
        Self::new(ErrorKind::Io(error.kind()), error.to_string())
    }
}
impl From<std::collections::TryReserveError> for Error {
    fn from(error: std::collections::TryReserveError) -> Self {
        Self::new(ErrorKind::LimitExceeded, error.to_string())
    }
}
impl From<std::string::FromUtf8Error> for Error {
    fn from(error: std::string::FromUtf8Error) -> Self {
        Self::new(ErrorKind::InvalidData, error.to_string())
    }
}
#[cfg(feature = "session")]
impl From<serde_json::Error> for Error {
    fn from(error: serde_json::Error) -> Self {
        let kind = error
            .io_error_kind()
            .map_or(ErrorKind::InvalidData, ErrorKind::Io);
        Self::new(kind, error.to_string())
    }
}
#[cfg(feature = "session")]
impl From<libghostty_vt::Error> for Error {
    fn from(error: libghostty_vt::Error) -> Self {
        use libghostty_vt::Error as Native;
        let kind = match error {
            Native::InvalidValue => ErrorKind::InvalidInput,
            Native::LimitExceeded | Native::OutOfMemory | Native::OutOfSpace { .. } => {
                ErrorKind::LimitExceeded
            }
            Native::Rejected => ErrorKind::Rejected,
            Native::Unsupported => ErrorKind::Unsupported,
            _ => ErrorKind::Native,
        };
        Self::new(kind, error.to_string())
    }
}
