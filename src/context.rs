//! OSC 3008 context reports are display metadata, never process authority.

use std::borrow::Cow;

use serde::{Deserialize, Serialize};

use super::{IntelligenceSource, display_text};

const MAX_DEPTH: usize = 32;
const MAX_ID_BYTES: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ExecutionContextKind {
    Boot,
    Container,
    Vm,
    Elevate,
    Chpriv,
    Subcontext,
    Remote,
    Shell,
    Command,
    App,
    Service,
    Session,
    /// Unknown context types remain visible without gaining special semantics.
    Unknown(String),
}

/// A child-reported context. All fields are untrusted, including PID and host names.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ExecutionContext {
    pub source: IntelligenceSource,
    /// Exact decoded protocol identity, not display-sanitized text.
    pub id: String,
    pub kind: Option<ExecutionContextKind>,
    pub user: Option<String>,
    pub hostname: Option<String>,
    pub pid: Option<u64>,
    pub comm: Option<String>,
    pub cwd: Option<String>,
    pub target_host: Option<String>,
    pub target_user: Option<String>,
    pub container: Option<String>,
    pub vm: Option<String>,
    pub session_id: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ContextExitReason {
    Success,
    Failure,
    Crash,
    Interrupt,
}

/// Latest explicitly ended command context, without command text or OS identity handles.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ContextExit {
    pub source: IntelligenceSource,
    pub context_id: String,
    pub reason: Option<ContextExitReason>,
    pub status: Option<u8>,
    pub signal: Option<String>,
}

/// Accepted starts clear the previous exit, including updates and returns to ancestors.
/// Ignored input and depth overflow leave both state slots unchanged. Matching ends
/// close the entire subtree; only an explicitly ended command reports an exit.
/// Non-command ends retain the latest command exit until the next accepted start.
/// Invalid fields are ignored independently, and the first valid duplicate wins.
pub(super) fn update(
    contexts: &mut Vec<ExecutionContext>,
    payload: &[u8],
    last_exit: &mut Option<ContextExit>,
) -> bool {
    let mut fields = payload.split(|byte| *byte == b';');
    let Some((action, encoded_id)) = fields.next().and_then(split_field) else {
        return false;
    };
    if action != b"start" && action != b"end" {
        return false;
    }
    let Some(id) = decode(encoded_id).filter(|id| {
        !id.is_empty()
            && id.len() <= MAX_ID_BYTES
            && id.bytes().all(|byte| (0x20..=0x7e).contains(&byte))
    }) else {
        return false;
    };
    let position = contexts
        .iter()
        .position(|context| context.id == id.as_ref());
    if action == b"end" {
        let Some(position) = position else {
            return false;
        };
        if contexts[position].kind == Some(ExecutionContextKind::Command) {
            let mut exit = ContextExit {
                source: IntelligenceSource::ExecutionContext,
                context_id: id.into_owned(),
                reason: None,
                status: None,
                signal: None,
            };
            for field in fields {
                let Some((key, value)) = split_field(field) else {
                    continue;
                };
                match key {
                    b"exit" if exit.reason.is_none() => {
                        exit.reason = decode(value).and_then(|value| match value.as_ref() {
                            "success" => Some(ContextExitReason::Success),
                            "failure" => Some(ContextExitReason::Failure),
                            "crash" => Some(ContextExitReason::Crash),
                            "interrupt" => Some(ContextExitReason::Interrupt),
                            _ => None,
                        });
                    }
                    b"status" if exit.status.is_none() => {
                        exit.status = decimal(value).and_then(|value| u8::try_from(value).ok());
                    }
                    b"signal" if exit.signal.is_none() => {
                        exit.signal = decode(value).and_then(|value| {
                            (value.starts_with("SIG")
                                && value.len() > 3
                                && value.len() <= 64
                                && value.bytes().all(|byte| {
                                    byte.is_ascii_uppercase()
                                        || byte.is_ascii_digit()
                                        || byte == b'_'
                                }))
                            .then(|| value.into_owned())
                        });
                    }
                    _ => {}
                }
            }
            *last_exit = Some(exit);
        }
        contexts.truncate(position);
        return true;
    }
    if position.is_none() && contexts.len() >= MAX_DEPTH {
        return false;
    }
    let mut context = ExecutionContext {
        source: IntelligenceSource::ExecutionContext,
        id: id.into_owned(),
        kind: None,
        user: None,
        hostname: None,
        pid: None,
        comm: None,
        cwd: None,
        target_host: None,
        target_user: None,
        container: None,
        vm: None,
        session_id: None,
    };
    for field in fields {
        let Some((key, value)) = split_field(field) else {
            continue;
        };
        match key {
            b"type" if context.kind.is_none() => {
                context.kind = decode(value).and_then(|value| {
                    Some(match value.as_ref() {
                        "boot" => ExecutionContextKind::Boot,
                        "container" => ExecutionContextKind::Container,
                        "vm" => ExecutionContextKind::Vm,
                        "elevate" => ExecutionContextKind::Elevate,
                        "chpriv" => ExecutionContextKind::Chpriv,
                        "subcontext" => ExecutionContextKind::Subcontext,
                        "remote" => ExecutionContextKind::Remote,
                        "shell" => ExecutionContextKind::Shell,
                        "command" => ExecutionContextKind::Command,
                        "app" => ExecutionContextKind::App,
                        "service" => ExecutionContextKind::Service,
                        "session" => ExecutionContextKind::Session,
                        _ => {
                            let value = display_text(value.as_bytes());
                            if value.is_empty() {
                                return None;
                            }
                            ExecutionContextKind::Unknown(value)
                        }
                    })
                });
            }
            b"pid" if context.pid.is_none() => context.pid = decimal(value),
            b"user" => set_text(&mut context.user, value),
            b"hostname" => set_text(&mut context.hostname, value),
            b"comm" => set_text(&mut context.comm, value),
            b"cwd" => set_text(&mut context.cwd, value),
            b"targethost" => set_text(&mut context.target_host, value),
            b"targetuser" => set_text(&mut context.target_user, value),
            b"container" => set_text(&mut context.container, value),
            b"vm" => set_text(&mut context.vm, value),
            b"sessionid" => set_text(&mut context.session_id, value),
            // Do not decode or retain command lines, boot/machine IDs, or pidfd IDs.
            _ => {}
        }
    }
    let had_exit = last_exit.take().is_some();
    if let Some(position) = position {
        let changed = had_exit || position + 1 != contexts.len() || contexts[position] != context;
        contexts.truncate(position + 1);
        contexts[position] = context;
        changed
    } else {
        contexts.push(context);
        true
    }
}

fn split_field(field: &[u8]) -> Option<(&[u8], &[u8])> {
    let separator = field.iter().position(|byte| *byte == b'=')?;
    Some((&field[..separator], &field[separator + 1..]))
}

fn set_text(slot: &mut Option<String>, value: &[u8]) {
    if slot.is_none() {
        *slot = text(value);
    }
}

fn text(value: &[u8]) -> Option<String> {
    let value = decode(value)?;
    let value = display_text(value.as_bytes());
    (!value.is_empty()).then_some(value)
}

fn decimal(value: &[u8]) -> Option<u64> {
    // Decimal fields cannot contain either of the two defined escapes.
    if value.is_empty() || !value.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(value).ok()?.parse().ok()
}

/// Decode only the specified escapes. Invalid UTF-8, controls, and malformed
/// escapes invalidate this field, not the other metadata fields in the sequence.
fn decode(value: &[u8]) -> Option<Cow<'_, str>> {
    if value.iter().any(u8::is_ascii_control) {
        return None;
    }
    let Some(first_escape) = value.iter().position(|byte| *byte == b'\\') else {
        return std::str::from_utf8(value).ok().map(Cow::Borrowed);
    };
    let mut decoded = Vec::with_capacity(value.len());
    decoded.extend_from_slice(&value[..first_escape]);
    let mut remaining = &value[first_escape..];
    while !remaining.is_empty() {
        if remaining[0] == b'\\' {
            let byte = match remaining.get(..4)? {
                b"\\x3b" | b"\\x3B" => b';',
                b"\\x5c" | b"\\x5C" => b'\\',
                _ => return None,
            };
            decoded.push(byte);
            remaining = &remaining[4..];
        } else {
            decoded.push(remaining[0]);
            remaining = &remaining[1..];
        }
    }
    String::from_utf8(decoded).ok().map(Cow::Owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn returns_replace_metadata_and_close_descendants() {
        let mut contexts = Vec::new();
        let mut exit = None;
        assert!(update(
            &mut contexts,
            b"start=shell;type=shell;user=alice;cwd=/old",
            &mut exit
        ));
        assert!(update(
            &mut contexts,
            b"start=command;type=command;comm=tool",
            &mut exit
        ));
        assert!(update(
            &mut contexts,
            b"start=shell;hostname=local",
            &mut exit
        ));
        assert_eq!(contexts.len(), 1);
        assert_eq!(contexts[0].kind, None);
        assert_eq!(contexts[0].user, None);
        assert_eq!(contexts[0].cwd, None);
        assert_eq!(contexts[0].hostname.as_deref(), Some("local"));
        assert_eq!(exit, None);
        assert!(!update(
            &mut contexts,
            b"start=shell;hostname=local",
            &mut exit
        ));
        assert!(!update(&mut contexts, b"end=command", &mut exit));
        assert!(update(&mut contexts, b"start=child", &mut exit));
        assert!(update(&mut contexts, b"end=shell", &mut exit));
        assert!(contexts.is_empty());
    }

    #[test]
    fn identities_and_values_decode_escapes_without_lossy_identity_changes() {
        let mut contexts = Vec::new();
        let mut exit = None;
        assert!(update(
            &mut contexts,
            b"start=a\\x3bb\\x5cc;cwd=/a\\x3bb\\x5cc;user=alice;type=future-kind",
            &mut exit,
        ));
        assert_eq!(contexts[0].id, "a;b\\c");
        assert_eq!(contexts[0].cwd.as_deref(), Some("/a;b\\c"));
        assert_eq!(
            contexts[0].kind,
            Some(ExecutionContextKind::Unknown("future-kind".into()))
        );
        assert!(!update(&mut contexts, b"end=a\\x3bb\\c", &mut exit));
        assert!(update(&mut contexts, b"end=a\\x3Bb\\x5Cc", &mut exit));
        assert!(contexts.is_empty());
    }

    #[test]
    fn invalid_fields_do_not_hide_valid_metadata_and_duplicates_are_first_valid() {
        let mut contexts = Vec::new();
        let mut exit = None;
        assert!(update(
            &mut contexts,
            b"start=id;user=bad\\escape;user=alice;user=mallory;pid=-1;pid=42;pid=43;type=command;type=shell;cwd=bad\x7f;hostname=host;comm=\xff;future=ignored;broken",
            &mut exit,
        ));
        let context = &contexts[0];
        assert_eq!(context.user.as_deref(), Some("alice"));
        assert_eq!(context.pid, Some(42));
        assert_eq!(context.kind, Some(ExecutionContextKind::Command));
        assert_eq!(context.cwd, None);
        assert_eq!(context.comm, None);
        assert_eq!(context.hostname.as_deref(), Some("host"));
        let original = contexts.clone();
        for invalid in [
            b"start=".as_slice(),
            b"start=non\xffascii",
            b"start=bad\x7fid",
            b"start=bad\\",
            b"unknown=id",
        ] {
            assert!(!update(&mut contexts, invalid, &mut exit));
            assert_eq!(contexts, original);
        }
        assert!(!update(
            &mut contexts,
            format!("start={}", "a".repeat(65)).as_bytes(),
            &mut exit
        ));
        assert!(update(
            &mut contexts,
            format!("start={}", "a".repeat(64)).as_bytes(),
            &mut exit
        ));
    }

    #[test]
    fn limits_preserve_ancestors_but_allow_updates_and_matching_ends() {
        let mut contexts = Vec::new();
        let mut exit = None;
        for index in 0..MAX_DEPTH {
            assert!(update(
                &mut contexts,
                format!("start={index}").as_bytes(),
                &mut exit
            ));
        }
        assert!(!update(&mut contexts, b"start=overflow", &mut exit));
        assert_eq!(contexts[0].id, "0");
        assert!(!update(&mut contexts, b"end=overflow", &mut exit));
        assert!(update(&mut contexts, b"start=0;comm=parent", &mut exit));
        assert_eq!(contexts.len(), 1);
        assert_eq!(contexts[0].comm.as_deref(), Some("parent"));
        assert!(update(&mut contexts, b"end=0", &mut exit));
        assert!(contexts.is_empty());
    }

    #[test]
    fn command_end_records_only_safe_metadata_and_new_start_clears_it() {
        let mut contexts = Vec::new();
        let mut exit = None;
        assert!(update(
            &mut contexts,
            b"start=cmd;type=command;cmdline=secret;machineid=private;bootid=private;pidfdid=123",
            &mut exit
        ));
        let serialized = serde_json::to_string(&contexts).unwrap();
        assert!(!serialized.contains("secret"));
        assert!(!serialized.contains("private"));
        assert!(!serialized.contains("pidfd"));
        assert!(update(&mut contexts, b"start=child;type=app", &mut exit));
        assert!(update(&mut contexts, b"end=cmd;exit=unknown;exit=crash;exit=success;status=256;status=139;status=0;signal=secret text;signal=SIGSEGV;signal=SIGKILL;cmdline=secret", &mut exit));
        assert!(contexts.is_empty());
        assert_eq!(
            exit,
            Some(ContextExit {
                source: IntelligenceSource::ExecutionContext,
                context_id: "cmd".into(),
                reason: Some(ContextExitReason::Crash),
                status: Some(139),
                signal: Some("SIGSEGV".into()),
            })
        );
        let retained = exit.clone();
        assert!(!update(&mut contexts, b"start=", &mut exit));
        assert!(!update(
            &mut contexts,
            b"end=missing;exit=success",
            &mut exit
        ));
        assert_eq!(exit, retained);
        assert!(update(&mut contexts, b"start=next", &mut exit));
        assert_eq!(exit, None);
        assert!(update(
            &mut contexts,
            b"end=next;exit=failure;status=1",
            &mut exit
        ));
        assert_eq!(exit, None);
    }

    #[test]
    fn display_fields_remove_invisible_formats_and_bound_multibyte_text() {
        let mut contexts = Vec::new();
        let mut exit = None;
        let payload = format!(
            "start=id;user=al\u{202e}ice;cwd={};pid=18446744073709551616;comm=tool",
            "é".repeat(3000)
        );
        assert!(update(&mut contexts, payload.as_bytes(), &mut exit));
        assert_eq!(contexts[0].user.as_deref(), Some("alice"));
        assert_eq!(contexts[0].cwd.as_ref().unwrap().len(), 4096);
        assert_eq!(contexts[0].pid, None);
        assert_eq!(contexts[0].comm.as_deref(), Some("tool"));
    }

    #[test]
    fn end_without_metadata_and_start_update_clear_previous_exit() {
        let mut contexts = Vec::new();
        let mut exit = None;
        assert!(update(&mut contexts, b"start=shell;type=shell", &mut exit));
        assert!(update(&mut contexts, b"start=cmd;type=command", &mut exit));
        assert!(update(&mut contexts, b"end=cmd", &mut exit));
        assert_eq!(exit.as_ref().unwrap().context_id, "cmd");
        assert_eq!(exit.as_ref().unwrap().reason, None);
        assert_eq!(exit.as_ref().unwrap().status, None);
        assert_eq!(exit.as_ref().unwrap().signal, None);
        assert!(update(&mut contexts, b"start=shell;type=shell", &mut exit));
        assert_eq!(exit, None);
        assert!(!update(&mut contexts, b"start=shell;type=shell", &mut exit));
    }

    #[test]
    fn unknown_type_does_not_become_known_through_display_sanitization() {
        let mut contexts = Vec::new();
        let mut exit = None;
        let payload = "start=id;type=com\u{202e}mand";
        assert!(update(&mut contexts, payload.as_bytes(), &mut exit));
        assert_eq!(
            contexts[0].kind,
            Some(ExecutionContextKind::Unknown("command".into())),
        );
        assert!(update(
            &mut contexts,
            b"end=id;exit=success;status=0",
            &mut exit
        ));
        assert_eq!(exit, None);
        assert!(update(
            &mut contexts,
            b"start=escaped;type=future\\x5ckind\\x3bname",
            &mut exit
        ));
        assert_eq!(
            contexts[0].kind,
            Some(ExecutionContextKind::Unknown("future\\kind;name".into())),
        );
    }
}
