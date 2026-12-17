use super::Session;
use crate::{Result, SessionOptions};
use serde::{Deserialize, Deserializer, Serialize, de};
use std::fmt;

// V1 readers predating command boundaries reject the added shell field.
// Accept both V1 forms (including 0.1.3); new checkpoints identify the change.
const VERSION: u32 = 2;
const MAX_BYTES: usize = 16 * 1024;

/// Parser continuation and host-owned replay metadata, never live session authority.
/// The opaque replay state is returned to the host; restoration never interprets it.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(try_from = "WireContinuation")]
pub struct CheckpointContinuation {
    version: u32,
    applied_bytes: u64,
    pending_extension: Vec<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending_command_reported: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    replay_state: Vec<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    shell: Option<ShellContinuation>,
}

/// Only command presence survives; no identity, text, timing, or authority does.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ShellContinuation {
    active: Option<crate::ShellProtocol>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireContinuation {
    version: u32,
    applied_bytes: u64,
    #[serde(deserialize_with = "bounded_bytes")]
    pending_extension: Vec<u8>,
    #[serde(default)]
    pending_command_reported: Option<bool>,
    #[serde(default, deserialize_with = "bounded_bytes")]
    replay_state: Vec<u8>,
    #[serde(default)]
    shell: Option<ShellContinuation>,
}

impl TryFrom<WireContinuation> for CheckpointContinuation {
    type Error = crate::Error;

    fn try_from(wire: WireContinuation) -> Result<Self> {
        let continuation = Self {
            version: wire.version,
            applied_bytes: wire.applied_bytes,
            pending_extension: wire.pending_extension,
            pending_command_reported: wire.pending_command_reported,
            replay_state: wire.replay_state,
            shell: wire.shell,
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

    #[cfg(feature = "document")]
    pub(crate) fn has_command_state(&self) -> bool {
        self.shell.is_some()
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
        if !(1..=VERSION).contains(&self.version) {
            return Err(crate::Error::data(
                "unsupported checkpoint continuation version",
            ));
        }
        if self.pending_extension.len() > MAX_BYTES || self.replay_state.len() > MAX_BYTES {
            return Err(crate::Error::data(
                "checkpoint continuation exceeds 16 KiB field limit",
            ));
        }
        if self.pending_command_reported.is_some() && !self.pending_extension.is_empty() {
            return Err(crate::Error::data(
                "checkpoint contains conflicting pending extensions",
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
    /// Retains pending extension metadata and active command presence, never command text or resume authority.
    pub fn checkpoint_continuation(&self) -> Result<CheckpointContinuation> {
        let effects = self.effects.borrow();
        let pending = &effects.pending_extension;
        if pending.len() > MAX_BYTES {
            return Err(crate::Error::data(
                "pending checkpoint extension exceeds 16 KiB",
            ));
        }
        let pending_command_reported = match pending.strip_prefix(b"633;") {
            Some(body) => crate::vt::osc633_continuation(body).flatten(),
            None => effects.pending_command_reported,
        };
        let pending_extension = if is_extension(pending) {
            pending.clone()
        } else {
            Vec::new()
        };
        let continuation = CheckpointContinuation {
            version: VERSION,
            applied_bytes: effects.applied_bytes,
            pending_extension,
            pending_command_reported,
            replay_state: Vec::new(),
            shell: Some(ShellContinuation {
                active: effects
                    .intelligence
                    .active_command()
                    .map(|record| record.protocol),
            }),
        };
        continuation.validate()?;
        Ok(continuation)
    }

    /// Restore a new process-free session under current host policy.
    /// Continuation never restores handles, permissions, prior reports, command timing, or reply delivery.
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
            effects.pending_command_reported = continuation.pending_command_reported;
            effects.applied_bytes = continuation.applied_bytes;
            if effects.semantic_capture != crate::SemanticCapture::Disabled
                && let Some(protocol) = continuation.shell.as_ref().and_then(|shell| shell.active)
            {
                effects.intelligence.restore_active_command(protocol);
            }
        }
        Ok(session)
    }
}

fn is_extension(bytes: &[u8]) -> bool {
    bytes.starts_with(b"26;")
        || bytes.starts_with(b"3008;")
        || bytes.strip_prefix(b"633;").is_some_and(|body| {
            crate::vt::osc633_continuation(body) == Some(None)
                && !body
                    .iter()
                    .any(|byte| matches!(byte, b'\x07' | b'\x18' | b'\x1a' | b'\x1b'))
        })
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
        let value =
            serde_json::json!({"version":VERSION + 1,"applied_bytes":0,"pending_extension":[]});
        assert!(serde_json::from_value::<CheckpointContinuation>(value).is_err());
        let value = serde_json::json!({"version":1,"applied_bytes":0,"pending_extension":[],"replay_state":vec![0; MAX_BYTES + 1]});
        assert!(serde_json::from_value::<CheckpointContinuation>(value).is_err());
    }

    #[test]
    fn shell_continuation_accepts_metadata_only_and_bounds_each_field() {
        let wire = |pending: &[u8], reported: Option<bool>| {
            serde_json::json!({
                "version": VERSION,
                "applied_bytes": 0,
                "pending_extension": pending,
                "pending_command_reported": reported,
            })
        };
        for pending in [
            b"633;E;secret;nonce".as_slice(),
            b"633;E;",
            b"633;P;Unknown=secret",
            b"633;P;Cwd=broken\\xGG",
            b"633;P;IsWindows=true",
            b"633;A;secret",
            b"633;D;bad",
            b"633;P;Cwd=/path\x1b",
        ] {
            assert!(serde_json::from_value::<CheckpointContinuation>(wire(pending, None)).is_err());
        }
        for pending in [
            b"633;A".as_slice(),
            b"633;B",
            b"633;C",
            b"633;D;-7",
            b"633;P;Cwd=/escaped\\x20path",
            "633;P;Cwd=/路径".as_bytes(),
            b"633;P;IsWindows=False",
            b"633;P;HasRichCommandDetection=True",
        ] {
            assert!(serde_json::from_value::<CheckpointContinuation>(wire(pending, None)).is_ok());
            for reported in [false, true] {
                assert!(
                    serde_json::from_value::<CheckpointContinuation>(wire(pending, Some(reported)))
                        .is_err()
                );
            }
        }
        for reported in [false, true] {
            assert!(
                serde_json::from_value::<CheckpointContinuation>(wire(b"", Some(reported))).is_ok()
            );
        }
        let mut pending = b"633;P;Cwd=".to_vec();
        pending.resize(MAX_BYTES, b'x');
        let continuation =
            serde_json::from_value::<CheckpointContinuation>(wire(&pending, None)).unwrap();
        assert!(
            continuation
                .clone()
                .with_replay_state(vec![0; MAX_BYTES])
                .is_ok()
        );
        assert!(
            continuation
                .with_replay_state(vec![0; MAX_BYTES + 1])
                .is_err()
        );
        pending.push(b'x');
        assert!(serde_json::from_value::<CheckpointContinuation>(wire(&pending, None)).is_err());
        let session = Session::replay(SessionOptions::default()).unwrap();
        session.effects.borrow_mut().pending_extension = pending;
        assert!(session.checkpoint_continuation().is_err());
    }
}

#[cfg(test)]
mod restore_tests {
    use super::*;

    fn assert_no_protocol_reports(session: &Session) {
        assert!(
            session
                .signal_transitions(0)
                .transitions
                .iter()
                .all(|transition| {
                    matches!(
                        transition.kind,
                        crate::SignalTransitionKind::InteractiveApplication(_)
                    )
                })
        );
    }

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

    #[test]
    fn osc633_checkpoint_retains_split_metadata_without_publishing_early() {
        for report in [
            b"\x1b]633;A\x1b".as_slice(),
            b"\x1b]633;B\x1b",
            b"\x1b]633;C\x1b",
            b"\x1b]633;D;-7\x1b",
            b"\x1b]633;P;Cwd=/private\\x20dir\\x0a\x1b",
            "\x1b]633;P;Cwd=/路径\x1b".as_bytes(),
            b"\x1b]633;P;IsWindows=False\x1b",
            b"\x1b]633;P;HasRichCommandDetection=True\x1b",
        ] {
            let mut source = Session::replay(SessionOptions::default()).unwrap();
            source.feed(report).unwrap();
            assert_no_protocol_reports(&source);
            let snapshot = source.snapshot().unwrap();
            let continuation = serde_json::from_slice::<CheckpointContinuation>(
                &serde_json::to_vec(&source.checkpoint_continuation().unwrap()).unwrap(),
            )
            .unwrap();
            let mut restored = Session::restore_with_continuation(
                &snapshot,
                &continuation,
                SessionOptions::default(),
            )
            .unwrap();
            assert_no_protocol_reports(&restored);
            restored.feed(b"\\").unwrap();
            source.feed(b"\\").unwrap();
            let expected = source.intelligence();
            let actual = restored.intelligence();
            assert_eq!(actual.shell, expected.shell);
            assert_eq!(actual.shell_properties, expected.shell_properties);
            assert_eq!(actual.cwd, expected.cwd);
            if report.starts_with(b"\x1b]633;P;Cwd=/private") {
                assert_eq!(actual.cwd.as_ref().unwrap().text, "/private dir");
                assert_eq!(
                    actual.shell_properties.as_ref().unwrap().cwd.as_deref(),
                    Some("/private dir")
                );
            }
            assert_eq!(
                actual.capabilities.osc633,
                crate::CapabilityEvidence::Observed
            );
            let revision = actual.revision;
            restored.feed(b"\\").unwrap();
            assert_eq!(restored.intelligence().revision, revision);

            let mut cancelled = Session::restore_with_continuation(
                &snapshot,
                &continuation,
                SessionOptions::default(),
            )
            .unwrap();
            cancelled.feed(b"x\\").unwrap();
            assert_no_protocol_reports(&cancelled);
        }
    }

    #[test]
    fn pending_command_checkpoints_retain_presence_but_no_command_or_nonce() {
        for capture in [
            crate::SemanticCapture::Metadata,
            crate::SemanticCapture::Full,
        ] {
            for command in [b"private-command\\x3bvalue".as_slice(), b""] {
                let mut source = Session::replay(SessionOptions {
                    semantic_capture: capture,
                    ..SessionOptions::default()
                })
                .unwrap();
                source.feed(b"\x1b]633;E;").unwrap();
                source.feed(command).unwrap();
                source.feed(b";private-nonce\x1b").unwrap();
                let snapshot = source.snapshot().unwrap();
                let continuation = source.checkpoint_continuation().unwrap();
                assert!(continuation.pending_extension.is_empty());
                assert_eq!(
                    continuation.pending_command_reported,
                    Some(!command.is_empty())
                );
                let wire = serde_json::to_value(&continuation).unwrap();
                assert_eq!(wire["pending_extension"], serde_json::json!([]));
                assert_eq!(wire["pending_command_reported"], !command.is_empty());
                let continuation = serde_json::from_value(wire).unwrap();
                let mut restored = Session::restore_with_continuation(
                    &snapshot,
                    &continuation,
                    SessionOptions {
                        semantic_capture: capture,
                        ..SessionOptions::default()
                    },
                )
                .unwrap();
                assert_no_protocol_reports(&restored);
                // A second checkpoint must retain the redacted pending indication.
                let continuation = restored.checkpoint_continuation().unwrap();
                assert_eq!(
                    continuation.pending_command_reported,
                    Some(!command.is_empty())
                );
                restored.feed(b"\\\x1b]633;C\x07").unwrap();
                assert_eq!(
                    restored.intelligence().shell.unwrap().command_reported,
                    !command.is_empty()
                );
                assert!(restored.last_command().is_some());
                let events = restored.events(0).unwrap();
                let event = events
                    .events
                    .iter()
                    .find(|event| event.kind == "command_line")
                    .unwrap();
                assert_eq!(event.data["command_reported"], !command.is_empty());
                if capture == crate::SemanticCapture::Full {
                    assert_eq!(event.data["command"], serde_json::json!([]));
                } else {
                    assert!(event.data.get("command").is_none());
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
                assert_no_protocol_reports(&cancelled);
                let mut disabled = Session::restore_with_continuation(
                    &snapshot,
                    &continuation,
                    SessionOptions {
                        semantic_capture: crate::SemanticCapture::Disabled,
                        ..SessionOptions::default()
                    },
                )
                .unwrap();
                disabled.feed(b"\\").unwrap();
                assert!(disabled.signal_transitions(0).transitions.is_empty());
            }
        }
    }
}

#[cfg(test)]
mod command_tests {
    use super::*;

    #[test]
    fn active_command_continuation_retains_presence_without_timing_or_authority() -> Result<()> {
        let mut source = Session::replay(SessionOptions::default())?;
        source.feed(b"\x1b]633;C\x07secret")?;
        let snapshot = source.snapshot()?;
        let continuation = source.checkpoint_continuation()?;
        assert!(!serde_json::to_string(&continuation)?.contains("secret"));
        let mut restored = Session::restore_with_continuation(
            &snapshot,
            &continuation,
            SessionOptions::default(),
        )?;
        let active = restored.last_command().unwrap();
        assert!(active.is_active());
        assert_eq!(active.started_at, None);
        assert_eq!(active.protocol, crate::ShellProtocol::Osc633);
        restored.feed(b"\x1b]633;D;3\x07")?;
        let completed = restored.last_command().unwrap();
        assert_eq!(completed.exit_code, Some(3));
        assert_eq!(completed.duration(), None);
        assert_eq!(restored.last_command_output()?, None);

        let disabled = Session::restore_with_continuation(
            &snapshot,
            &continuation,
            SessionOptions {
                semantic_capture: crate::SemanticCapture::Disabled,
                ..SessionOptions::default()
            },
        )?;
        assert!(disabled.last_command().is_none());
        Ok(())
    }
}
