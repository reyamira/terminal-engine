//! Process completion independent of its shell-compatible numeric projection.

/// How an owned child or host-provided process ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProcessTermination {
    Exited {
        code: i32,
    },
    Signaled {
        signal: i32,
        core_dumped: bool,
    },
    /// Waiting failed; no process exit status was obtained.
    WaitFailed {
        errno: Option<i32>,
    },
}

impl ProcessTermination {
    /// Compatibility projection: signals use 128 + signal, wait failures use 255.
    pub fn exit_code(self) -> i32 {
        match self {
            Self::Exited { code } => code,
            Self::Signaled { signal, .. } => 128 + signal,
            Self::WaitFailed { .. } => 255,
        }
    }
}

// Owned Unix children exit with 0..=255. Preserve those atomic values and -1
// for live children; negative ranges retain signals/core flags and wait errors.
#[cfg(any(feature = "pty", all(test, unix)))]
const SIGNAL_BASE: i32 = -2;
#[cfg(any(feature = "pty", all(test, unix)))]
const WAIT_FAILED_BASE: i32 = -258;

#[cfg(any(feature = "pty", all(test, unix)))]
impl ProcessTermination {
    pub(crate) fn from_wait(result: std::io::Result<std::process::ExitStatus>) -> Self {
        use std::os::unix::process::ExitStatusExt;
        match result {
            Ok(status) => match status.code() {
                Some(code) => Self::Exited { code },
                None => Self::Signaled {
                    signal: status
                        .signal()
                        .expect("wait returned a terminal process status"),
                    core_dumped: status.core_dumped(),
                },
            },
            Err(error) => Self::WaitFailed {
                errno: error.raw_os_error(),
            },
        }
    }

    /// Encode only statuses returned by an owned Unix child, not host values.
    pub(crate) fn encode(self) -> i32 {
        match self {
            Self::Exited { code } => code,
            Self::Signaled {
                signal,
                core_dumped,
            } => SIGNAL_BASE - signal * 2 - i32::from(core_dumped),
            Self::WaitFailed { errno } => WAIT_FAILED_BASE - errno.unwrap_or(0),
        }
    }

    pub(crate) fn decode(value: i32) -> Option<Self> {
        match value {
            -1 => None,
            0.. => Some(Self::Exited { code: value }),
            WAIT_FAILED_BASE..=-2 => {
                if value == WAIT_FAILED_BASE {
                    return Some(Self::WaitFailed { errno: None });
                }
                let value = SIGNAL_BASE - value;
                Some(Self::Signaled {
                    signal: value / 2,
                    core_dumped: value % 2 != 0,
                })
            }
            _ => Some(Self::WaitFailed {
                errno: Some(WAIT_FAILED_BASE - value),
            }),
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::ProcessTermination;
    use std::{io, os::unix::process::ExitStatusExt, process::ExitStatus};

    #[test]
    fn wait_results_preserve_exit_signal_core_and_failure() {
        let outcomes = [
            (0, ProcessTermination::Exited { code: 0 }),
            (255 << 8, ProcessTermination::Exited { code: 255 }),
            (
                9,
                ProcessTermination::Signaled {
                    signal: 9,
                    core_dumped: false,
                },
            ),
            (
                11 | 0x80,
                ProcessTermination::Signaled {
                    signal: 11,
                    core_dumped: true,
                },
            ),
        ];
        for (raw, expected) in outcomes {
            let termination = ProcessTermination::from_wait(Ok(ExitStatus::from_raw(raw)));
            assert_eq!(termination, expected);
            assert_eq!(
                ProcessTermination::decode(termination.encode()),
                Some(expected)
            );
        }
        for error in [
            io::Error::from_raw_os_error(10),
            io::Error::other("wait failed"),
        ] {
            let expected = ProcessTermination::WaitFailed {
                errno: error.raw_os_error(),
            };
            let termination = ProcessTermination::from_wait(Err(error));
            assert_eq!(termination, expected);
            assert_eq!(
                ProcessTermination::decode(termination.encode()),
                Some(expected)
            );
        }
        assert_eq!(ProcessTermination::decode(-1), None);
    }

    #[test]
    fn compatibility_projection_does_not_conflate_structured_outcomes() {
        let exit = ProcessTermination::Exited { code: 139 };
        let signal = ProcessTermination::Signaled {
            signal: 11,
            core_dumped: true,
        };
        assert_eq!(exit.exit_code(), signal.exit_code());
        assert_ne!(exit, signal);
        assert_eq!(
            ProcessTermination::WaitFailed { errno: Some(10) }.exit_code(),
            255
        );
        assert_eq!(
            serde_json::to_value(signal).unwrap(),
            serde_json::json!({"kind": "signaled", "signal": 11, "core_dumped": true})
        );
    }
}
