//! Failures that require different recovery at the native Vulkan boundary.
use std::{error::Error as StdError, fmt, io};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ErrorKind {
    State,
    InvalidInput,
    LimitExceeded,
    Unsupported,
    DeviceLost,
    RecoveryRequired,
    OutOfMemory,
    Timeout,
    Io(io::ErrorKind),
    Native,
}

#[derive(Debug)]
pub struct Error {
    kind: ErrorKind,
    message: String,
    source: Option<Box<dyn StdError + Send + Sync>>,
}
impl Error {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            source: None,
        }
    }
    pub fn kind(&self) -> ErrorKind {
        self.kind
    }
    pub fn with_source(kind: ErrorKind, source: impl StdError + Send + Sync + 'static) -> Self {
        Self {
            kind,
            message: source.to_string(),
            source: Some(Box::new(source)),
        }
    }
    pub(crate) fn unsupported(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Unsupported, message)
    }
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}
impl StdError for Error {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        self.source.as_deref().map(|source| source as _)
    }
}
impl From<&str> for Error {
    fn from(message: &str) -> Self {
        Self::new(ErrorKind::State, message)
    }
}
impl From<String> for Error {
    fn from(message: String) -> Self {
        Self::new(ErrorKind::State, message)
    }
}
impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::with_source(ErrorKind::Io(error.kind()), error)
    }
}
impl From<rustix::io::Errno> for Error {
    fn from(error: rustix::io::Errno) -> Self {
        Self::with_source(
            ErrorKind::Io(io::Error::from_raw_os_error(error.raw_os_error()).kind()),
            error,
        )
    }
}
impl From<std::num::TryFromIntError> for Error {
    fn from(error: std::num::TryFromIntError) -> Self {
        Self::with_source(ErrorKind::LimitExceeded, error)
    }
}
impl From<ash::vk::Result> for Error {
    fn from(error: ash::vk::Result) -> Self {
        use ash::vk::Result as Vk;
        let kind = match error {
            Vk::ERROR_DEVICE_LOST => ErrorKind::DeviceLost,
            Vk::ERROR_OUT_OF_HOST_MEMORY | Vk::ERROR_OUT_OF_DEVICE_MEMORY => ErrorKind::OutOfMemory,
            Vk::TIMEOUT => ErrorKind::Timeout,
            Vk::ERROR_EXTENSION_NOT_PRESENT
            | Vk::ERROR_FEATURE_NOT_PRESENT
            | Vk::ERROR_FORMAT_NOT_SUPPORTED
            | Vk::ERROR_INCOMPATIBLE_DRIVER => ErrorKind::Unsupported,
            Vk::ERROR_INVALID_EXTERNAL_HANDLE => ErrorKind::InvalidInput,
            _ => ErrorKind::Native,
        };
        Self::with_source(kind, error)
    }
}
impl From<wgpu::hal::DeviceError> for Error {
    fn from(error: wgpu::hal::DeviceError) -> Self {
        let kind = match error {
            wgpu::hal::DeviceError::Lost => ErrorKind::DeviceLost,
            wgpu::hal::DeviceError::OutOfMemory => ErrorKind::OutOfMemory,
            _ => ErrorKind::Native,
        };
        Self::with_source(kind, error)
    }
}
impl From<wgpu::RequestDeviceError> for Error {
    fn from(error: wgpu::RequestDeviceError) -> Self {
        let mut source = error.source();
        let mut kind = ErrorKind::Native;
        while let Some(cause) = source {
            if let Some(error) = cause.downcast_ref::<wgpu::hal::DeviceError>() {
                kind = match error {
                    wgpu::hal::DeviceError::Lost => ErrorKind::DeviceLost,
                    wgpu::hal::DeviceError::OutOfMemory => ErrorKind::OutOfMemory,
                    _ => ErrorKind::Native,
                };
                break;
            }
            source = cause.source();
        }
        Self::with_source(kind, error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_failures_preserve_recovery_and_source() {
        for (source, kind) in [
            (ash::vk::Result::ERROR_DEVICE_LOST, ErrorKind::DeviceLost),
            (
                ash::vk::Result::ERROR_OUT_OF_DEVICE_MEMORY,
                ErrorKind::OutOfMemory,
            ),
            (ash::vk::Result::TIMEOUT, ErrorKind::Timeout),
            (
                ash::vk::Result::ERROR_FORMAT_NOT_SUPPORTED,
                ErrorKind::Unsupported,
            ),
            (
                ash::vk::Result::ERROR_INVALID_EXTERNAL_HANDLE,
                ErrorKind::InvalidInput,
            ),
        ] {
            let error = Error::from(source);
            assert_eq!(error.kind(), kind);
            assert_eq!(
                error.source().unwrap().downcast_ref::<ash::vk::Result>(),
                Some(&source)
            );
        }
        let error = Error::from(wgpu::hal::DeviceError::Lost);
        assert_eq!(error.kind(), ErrorKind::DeviceLost);
        assert!(error.source().unwrap().is::<wgpu::hal::DeviceError>());
    }
}
