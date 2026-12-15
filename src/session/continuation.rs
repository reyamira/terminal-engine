use super::Session;
use crate::{Result, SessionOptions};
use serde::{Deserialize, Deserializer, Serialize, de};
use std::fmt;

const VERSION: u32 = 1;
const MAX_BYTES: usize = 16 * 1024;

/// Parser continuation and host-owned replay metadata, never live session authority.
/// The opaque replay state is returned to the host; restoration never interprets it.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(try_from = "WireContinuation")]
pub struct CheckpointContinuation {
    version: u32,
    applied_bytes: u64,
    pending_extension: Vec<u8>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    replay_state: Vec<u8>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireContinuation {
    version: u32,
    applied_bytes: u64,
    #[serde(deserialize_with = "bounded_bytes")]
    pending_extension: Vec<u8>,
    #[serde(default, deserialize_with = "bounded_bytes")]
    replay_state: Vec<u8>,
}

impl TryFrom<WireContinuation> for CheckpointContinuation {
    type Error = crate::Error;

    fn try_from(wire: WireContinuation) -> Result<Self> {
        let continuation = Self {
            version: wire.version,
            applied_bytes: wire.applied_bytes,
            pending_extension: wire.pending_extension,
            replay_state: wire.replay_state,
        };
        continuation.validate()?;
        Ok(continuation)
    }
}

impl CheckpointContinuation {
    /// Number of output bytes applied before this checkpoint, not a transport acknowledgement.
    pub fn applied_bytes(&self) -> u64 {
        self.applied_bytes
    }

    pub fn replay_state(&self) -> &[u8] {
        &self.replay_state
    }

    /// Store at most 16 KiB of host-defined metadata. Do not include secrets or capabilities.
    pub fn with_replay_state(mut self, replay_state: Vec<u8>) -> Result<Self> {
        if replay_state.len() > MAX_BYTES {
            return Err(crate::Error::data("checkpoint replay state exceeds 16 KiB"));
        }
        self.replay_state = replay_state;
        Ok(self)
    }

    pub(crate) fn validate(&self) -> Result<()> {
        if self.version != VERSION {
            return Err(crate::Error::data(
                "unsupported checkpoint continuation version",
            ));
        }
        if self.pending_extension.len() > MAX_BYTES || self.replay_state.len() > MAX_BYTES {
            return Err(crate::Error::data(
                "checkpoint continuation exceeds 16 KiB field limit",
            ));
        }
        if !self.pending_extension.is_empty() && !is_extension(&self.pending_extension) {
            return Err(crate::Error::data(
                "checkpoint contains an unsupported pending extension",
            ));
        }
        Ok(())
    }

    #[cfg(feature = "recording")]
    pub(crate) fn heap_capacity_bytes(&self) -> usize {
        self.pending_extension
            .capacity()
            .saturating_add(self.replay_state.capacity())
    }
}

impl Session {
    /// Capture the host-side parser state omitted by the raw native snapshot API.
    /// Only pending OSC 26 and OSC 3008 reports are retained; resume reports are excluded.
    pub fn checkpoint_continuation(&self) -> Result<CheckpointContinuation> {
        let effects = self.effects.borrow();
        let pending_extension = if is_extension(&effects.pending_extension) {
            if effects.pending_extension.len() > MAX_BYTES {
                return Err(crate::Error::data(
                    "pending checkpoint extension exceeds 16 KiB",
                ));
            }
            effects.pending_extension.clone()
        } else {
            Vec::new()
        };
        let continuation = CheckpointContinuation {
            version: VERSION,
            applied_bytes: effects.applied_bytes,
            pending_extension,
            replay_state: Vec::new(),
        };
        continuation.validate()?;
        Ok(continuation)
    }

    /// Restore a new process-free session under current host policy.
    /// Continuation never restores handles, permissions, prior intelligence, or reply delivery.
    pub fn restore_with_continuation(
        snapshot: &[u8],
        continuation: &CheckpointContinuation,
        options: SessionOptions,
    ) -> Result<Self> {
        continuation.validate()?;
        let session = Self::restore(snapshot, options)?;
        {
            let mut effects = session.effects.borrow_mut();
            effects
                .pending_extension
                .clone_from(&continuation.pending_extension);
            effects.applied_bytes = continuation.applied_bytes;
        }
        Ok(session)
    }
}

fn is_extension(bytes: &[u8]) -> bool {
    bytes.starts_with(b"26;") || bytes.starts_with(b"3008;")
}

fn bounded_bytes<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Vec<u8>, D::Error> {
    struct Bytes;
    impl<'de> de::Visitor<'de> for Bytes {
        type Value = Vec<u8>;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("at most 16 KiB of bytes")
        }

        fn visit_seq<A: de::SeqAccess<'de>>(
            self,
            mut sequence: A,
        ) -> std::result::Result<Vec<u8>, A::Error> {
            let mut bytes = Vec::new();
            while let Some(byte) = sequence.next_element::<u8>()? {
                if bytes.len() == MAX_BYTES {
                    return Err(de::Error::custom(
                        "checkpoint continuation exceeds 16 KiB field limit",
                    ));
                }
                bytes.push(byte);
            }
            Ok(bytes)
        }
    }
    deserializer.deserialize_seq(Bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_authority_unknown_versions_and_oversized_fields() {
        for pending in [b"7577;secret".as_slice(), b"88;secret".as_slice()] {
            let value =
                serde_json::json!({"version":1,"applied_bytes":0,"pending_extension":pending});
            assert!(serde_json::from_value::<CheckpointContinuation>(value).is_err());
        }
        let value = serde_json::json!({"version":2,"applied_bytes":0,"pending_extension":[]});
        assert!(serde_json::from_value::<CheckpointContinuation>(value).is_err());
        let value = serde_json::json!({"version":1,"applied_bytes":0,"pending_extension":[],"replay_state":vec![0; MAX_BYTES + 1]});
        assert!(serde_json::from_value::<CheckpointContinuation>(value).is_err());
    }
}

#[cfg(test)]
mod restore_tests {
    use super::*;

    #[test]
    fn continuation_waits_for_backslash_and_drops_resume_authority() {
        for report in [
            b"\x1b]26;CodeAgent=codex\x1b".as_slice(),
            b"\x1b]3008;start=work;type=app\x1b".as_slice(),
        ] {
            let mut source = Session::replay(SessionOptions::default()).unwrap();
            source
                .feed(b"\x1b]3008;start=prior;type=remote\x07")
                .unwrap();
            source.feed(report).unwrap();
            let snapshot = source.snapshot().unwrap();
            let continuation = source.checkpoint_continuation().unwrap();
            assert_eq!(
                continuation.applied_bytes(),
                source.effects.borrow().applied_bytes
            );
            let mut restored = Session::restore_with_continuation(
                &snapshot,
                &continuation,
                SessionOptions::default(),
            )
            .unwrap();
            assert!(restored.intelligence().contexts.is_empty());
            assert!(restored.intelligence().agent.is_none());
            restored.feed(b"\\").unwrap();
            if report.starts_with(b"\x1b]26;") {
                assert_eq!(restored.intelligence().agent.unwrap().code_agent, "codex");
            } else {
                assert_eq!(restored.intelligence().contexts.len(), 1);
            }
            let revision = restored.intelligence().revision;
            restored.feed(b"\\").unwrap();
            assert_eq!(restored.intelligence().revision, revision);

            let mut cancelled = Session::restore_with_continuation(
                &snapshot,
                &continuation,
                SessionOptions::default(),
            )
            .unwrap();
            cancelled.feed(b"x\\").unwrap();
            assert!(cancelled.intelligence().contexts.is_empty());
            assert!(cancelled.intelligence().agent.is_none());
        }
        let session = Session::replay(SessionOptions::default()).unwrap();
        for report in [b"7577;secret".as_slice(), b"88;secret".as_slice()] {
            session.effects.borrow_mut().pending_extension = report.to_vec();
            let continuation = session.checkpoint_continuation().unwrap();
            assert!(continuation.pending_extension.is_empty());
            assert!(
                !String::from_utf8(serde_json::to_vec(&continuation).unwrap())
                    .unwrap()
                    .contains("secret")
            );
        }
    }
}
