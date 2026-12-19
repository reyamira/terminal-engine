//! Negotiated application failures. Diagnostic text never controls transport recovery.
use crate::Error;
use serde::{Deserialize, Serialize};
use terminal_engine::persistence::{Error as PersistenceError, ErrorKind as PersistenceKind};

/// Portable remote category and diagnostics. Unknown categories remain opaque failures.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RemoteFailure {
    category: String,
    message: String,
}

impl From<Error> for RemoteFailure {
    fn from(error: Error) -> Self {
        let (category, message) = match error {
            Error::Denied => ("denied", "access denied".into()),
            Error::Busy => ("busy", "remote service is busy".into()),
            Error::WriterOwned => ("writer_owned", Error::WriterOwned.to_string()),
            Error::Invalid(message) => ("invalid", message),
            Error::Uncertain(message) => ("uncertain", message),
            Error::Persistence(error) => {
                let category = match error.kind {
                    PersistenceKind::InvalidEnvelope => "persistence.invalid_envelope",
                    PersistenceKind::UnsupportedVersion => "persistence.unsupported_version",
                    PersistenceKind::IncompatibleNative => "persistence.incompatible_native",
                    PersistenceKind::Integrity => "persistence.integrity",
                    PersistenceKind::LimitExceeded => "persistence.limit_exceeded",
                    PersistenceKind::Compression => "persistence.compression",
                    PersistenceKind::MissingBase => "persistence.missing_base",
                    PersistenceKind::InvalidDelta => "persistence.invalid_delta",
                    PersistenceKind::NativeSnapshot => "persistence.native_snapshot",
                    _ => {
                        return Self {
                            category: "remote".into(),
                            message: error.to_string(),
                        };
                    }
                };
                (category, error.message)
            }
            // A host-side connection or I/O failure is an application result here.
            // Reconstructing a client transport error could replay a safe read.
            other => ("remote", other.to_string()),
        };
        Self {
            category: category.into(),
            message,
        }
    }
}

impl RemoteFailure {
    pub fn into_error(self) -> Error {
        let kind = match self.category.as_str() {
            "denied" => return Error::Denied,
            "busy" => return Error::Busy,
            "writer_owned" => return Error::WriterOwned,
            "invalid" => return Error::Invalid(self.message),
            "uncertain" => return Error::Uncertain(self.message),
            "persistence.invalid_envelope" => PersistenceKind::InvalidEnvelope,
            "persistence.unsupported_version" => PersistenceKind::UnsupportedVersion,
            "persistence.incompatible_native" => PersistenceKind::IncompatibleNative,
            "persistence.integrity" => PersistenceKind::Integrity,
            "persistence.limit_exceeded" => PersistenceKind::LimitExceeded,
            "persistence.compression" => PersistenceKind::Compression,
            "persistence.missing_base" => PersistenceKind::MissingBase,
            "persistence.invalid_delta" => PersistenceKind::InvalidDelta,
            "persistence.native_snapshot" => PersistenceKind::NativeSnapshot,
            _ => return Error::Remote(self.message),
        };
        Error::Persistence(PersistenceError {
            kind,
            message: self.message,
        })
    }

    pub(crate) fn is_uncertain(&self) -> bool {
        self.category == "uncertain"
    }

    pub(crate) fn message(self) -> String {
        self.message
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(error: Error) -> Error {
        let failure = RemoteFailure::from(error);
        let bytes = serde_json::to_vec(&failure).unwrap();
        serde_json::from_slice::<RemoteFailure>(&bytes)
            .unwrap()
            .into_error()
    }

    #[test]
    fn categories_survive_without_parsing_diagnostics() {
        assert!(matches!(roundtrip(Error::Denied), Error::Denied));
        assert!(matches!(roundtrip(Error::Busy), Error::Busy));
        let message = "access denied; disconnected; remote service is busy";
        assert!(matches!(
            roundtrip(Error::Invalid(message.into())),
            Error::Invalid(text) if text == message
        ));
        assert!(matches!(
            roundtrip(Error::Remote(message.into())),
            Error::Remote(text) if text == message
        ));
        assert!(matches!(
            roundtrip(Error::Uncertain(message.into())),
            Error::Uncertain(text) if text == message
        ));
        for kind in [
            PersistenceKind::InvalidEnvelope,
            PersistenceKind::UnsupportedVersion,
            PersistenceKind::IncompatibleNative,
            PersistenceKind::Integrity,
            PersistenceKind::LimitExceeded,
            PersistenceKind::Compression,
            PersistenceKind::MissingBase,
            PersistenceKind::InvalidDelta,
            PersistenceKind::NativeSnapshot,
        ] {
            assert!(matches!(
                roundtrip(PersistenceError { kind, message: message.into() }.into()),
                Error::Persistence(error) if error.kind == kind && error.message == message
            ));
        }
    }

    #[test]
    fn unknown_and_host_transport_failures_stay_application_results() {
        for category in ["future", "persistence.future", "io", "disconnected"] {
            let failure: RemoteFailure = serde_json::from_value(serde_json::json!({
                "category": category,
                "message": "access denied",
            }))
            .unwrap();
            assert!(matches!(
                failure.into_error(),
                Error::Remote(message) if message == "access denied"
            ));
        }
        for error in [
            Error::Disconnected("host disconnected".into()),
            Error::Io(std::io::Error::from(std::io::ErrorKind::NotConnected)),
        ] {
            assert!(matches!(roundtrip(error), Error::Remote(_)));
        }
    }
}
