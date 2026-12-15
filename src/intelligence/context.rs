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

#[derive(Default)]
pub(super) struct ContextUpdate {
    pub changed: bool,
    pub exit_reported: bool,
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
) -> ContextUpdate {
    let mut fields = payload.split(|byte| *byte == b';');
    let Some((action, encoded_id)) = fields.next().and_then(split_field) else {
        return ContextUpdate::default();
    };
    if action != b"start" && action != b"end" {
        return ContextUpdate::default();
    }
    let Some(id) = decode(encoded_id).filter(|id| {
        !id.is_empty()
            && id.len() <= MAX_ID_BYTES
            && id.bytes().all(|byte| (0x20..=0x7e).contains(&byte))
    }) else {
        return ContextUpdate::default();
    };
    let position = contexts
        .iter()
        .position(|context| context.id == id.as_ref());
    if action == b"end" {
        let Some(position) = position else {
            return ContextUpdate::default();
        };
        let exit_reported = contexts[position].kind == Some(ExecutionContextKind::Command);
        if exit_reported {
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
        return ContextUpdate {
            changed: true,
            exit_reported,
        };
    }
    if position.is_none() && contexts.len() >= MAX_DEPTH {
        return ContextUpdate::default();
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
        ContextUpdate {
            changed,
            exit_reported: false,
        }
    } else {
        contexts.push(context);
        ContextUpdate {
            changed: true,
            exit_reported: false,
        }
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
mod tests;
