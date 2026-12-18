//! Shell protocol normalization after native framing and cancellation.
use std::borrow::Cow;

use libghostty_vt::Terminal;
use serde_json::json;

use super::Effects;
use crate::{Event, SemanticCapture, ShellPhase, ShellProtocol};

enum Report<'a> {
    Marker {
        phase: ShellPhase,
        exit_code: Option<i32>,
    },
    Command {
        reported: bool,
        text: Cow<'a, [u8]>,
    },
    Property {
        name: &'a [u8],
        value: Cow<'a, [u8]>,
    },
}

fn parse(body: &[u8], capture_command: bool) -> Option<Report<'_>> {
    let (action, rest) = split(body, b';');
    let phase = match action {
        b"A" if rest.is_none() => ShellPhase::PromptStart,
        b"B" if rest.is_none() => ShellPhase::InputStart,
        b"C" if rest.is_none() => ShellPhase::OutputStart,
        b"D" => ShellPhase::CommandEnd,
        b"E" => {
            // The optional second field is a nonce, not part of the command.
            let (command, _) = split(rest?, b';');
            let text = if capture_command {
                unescape(command)?
            } else {
                decode(command, |_| {})?;
                Cow::Borrowed(b"".as_slice())
            };
            return Some(Report::Command {
                reported: !command.is_empty(),
                text,
            });
        }
        b"P" => {
            let (name, value) = split(rest?, b'=');
            if !matches!(name, b"Cwd" | b"IsWindows" | b"HasRichCommandDetection") {
                return None;
            }
            let value = unescape(value?)?;
            if name != b"Cwd" && !matches!(value.as_ref(), b"True" | b"False") {
                return None;
            }
            return Some(Report::Property { name, value });
        }
        _ => return None,
    };
    let exit_code = match (phase, rest) {
        (ShellPhase::CommandEnd, Some(value)) => {
            Some(std::str::from_utf8(value).ok()?.parse::<i32>().ok()?)
        }
        _ => None,
    };
    Some(Report::Marker { phase, exit_code })
}

/// A pending command retains presence only, even when full capture is enabled.
pub(crate) fn osc633_continuation(body: &[u8]) -> Option<Option<bool>> {
    match parse(body, false)? {
        Report::Command { reported, .. } => Some(Some(reported)),
        _ => Some(None),
    }
}

pub(super) fn osc633(state: &mut Effects, term: &Terminal<'_, '_>, body: &[u8]) {
    if state.semantic_capture == SemanticCapture::Disabled {
        return;
    }
    let Some(report) = parse(body, state.semantic_capture == SemanticCapture::Full) else {
        return;
    };
    let (phase, exit_code) = match report {
        Report::Command { reported, text } => {
            osc633_command(state, term, reported, &text);
            return;
        }
        Report::Property { name, value } => {
            state.apply_intelligence(Event::ShellProperty {
                name,
                value: &value,
            });
            if name == b"Cwd" {
                state.cwd_changed = Some(Some(crate::display_text(&value)));
            }
            return;
        }
        Report::Marker { phase, exit_code } => (phase, exit_code),
    };
    let command_reported = phase == ShellPhase::OutputStart
        && state.intelligence.shell_signal().is_some_and(|shell| {
            shell.protocol == ShellProtocol::Osc633
                && shell.phase == ShellPhase::CommandLine
                && shell.command_reported
        });
    osc633_marker(state, term, phase, command_reported, exit_code, b"");
}

pub(super) fn osc633_command(
    state: &mut Effects,
    term: &Terminal<'_, '_>,
    reported: bool,
    command: &[u8],
) {
    if state.semantic_capture != SemanticCapture::Disabled {
        osc633_marker(
            state,
            term,
            ShellPhase::CommandLine,
            reported,
            None,
            command,
        );
    }
}

fn osc633_marker(
    state: &mut Effects,
    term: &Terminal<'_, '_>,
    phase: ShellPhase,
    command_reported: bool,
    exit_code: Option<i32>,
    command: &[u8],
) {
    state.shell(
        term,
        Event::Shell {
            protocol: ShellProtocol::Osc633,
            phase,
            prompt_kind: None,
            command_reported,
            error_reported: false,
            exit_code,
            aid: b"",
            redraw: None,
            click_mode: None,
            special_key: None,
            click_events: None,
        },
        command,
        b"",
    );
}

impl Effects {
    pub(super) fn shell(
        &mut self,
        term: &Terminal<'_, '_>,
        marker: Event<'_>,
        command: &[u8],
        error: &[u8],
    ) {
        let Event::Shell {
            phase,
            #[cfg(feature = "automation")]
            prompt_kind,
            protocol,
            command_reported,
            error_reported,
            exit_code,
            ..
        } = marker
        else {
            return;
        };
        #[cfg(feature = "automation")]
        if matches!(phase, ShellPhase::PromptStart | ShellPhase::InputStart) {
            self.prompt_revision = self.prompt_revision.wrapping_add(1);
            if phase == ShellPhase::PromptStart
                && matches!(prompt_kind, None | Some(crate::ShellPromptKind::Primary))
            {
                self.prompt_start_revision = self.prompt_start_revision.wrapping_add(1);
            }
        }
        self.apply_intelligence(marker);
        if phase == ShellPhase::PromptStart {
            let prompt = self.intelligence.prompts().next_back().copied();
            if let Some(prompt) = prompt
                && prompt.revision == self.intelligence.revision()
                && let Err(error) = self.output_marks.observe_prompt(term, prompt)
            {
                self.push(
                    "error",
                    json!({"error":format!("tracking prompt: {error}")}),
                );
            }
        }
        if matches!(phase, ShellPhase::OutputStart | ShellPhase::CommandEnd)
            && let Some(record) = self.intelligence.latest_command().copied()
            && record.revision == self.intelligence.revision()
            && let Err(error) = self.output_marks.observe(term, record, phase)
        {
            self.push(
                "error",
                json!({"error":format!("tracking command output: {error}")}),
            );
        }
        #[cfg(feature = "document")]
        if phase == ShellPhase::OutputStart
            && let Some(record) = self.intelligence.active_command()
            && record.revision == self.intelligence.revision()
            && let Some(document) = &self.document
            && document.screens_private()
            && let Some(limit) = document.output_limit(record.id.0)
        {
            self.output_marks.require_fresh_output(record.id, limit);
        }
        #[cfg(feature = "document")]
        if matches!(phase, ShellPhase::CommandEnd | ShellPhase::PromptStart)
            && let Some(record) = self.intelligence.latest_command().copied()
            && record.revision == self.intelligence.revision()
            && record.boundary.is_some()
            && let Some(document) = &mut self.document
        {
            use crate::document::{Output, Unavailable};
            let output = if phase != ShellPhase::CommandEnd {
                Output::Unavailable(Unavailable::MissingCompletion)
            } else if record.started_at.is_none() || document.started_before_capture(record.id.0) {
                Output::Unavailable(Unavailable::MissingStart)
            } else if let Some(limit) = document.output_limit(record.id.0) {
                self.output_marks.read_document(term, record.id, limit)
            } else {
                Output::Unavailable(Unavailable::Privacy)
            };
            document.observe(record, output, false);
            self.output_marks.clear_document_output();
        }
        self.output_marks
            .retain_history(self.intelligence.command_history());
        let kind = match phase {
            ShellPhase::PromptStart => "prompt_start",
            ShellPhase::InputStart => "input_start",
            ShellPhase::OutputStart => "output_start",
            ShellPhase::CommandEnd => "command_end",
            ShellPhase::CommandLine => "command_line",
        };
        let mut data = json!({"protocol":protocol, "command_reported":command_reported, "error_reported":error_reported, "exit_code":exit_code});
        if self.semantic_capture == SemanticCapture::Full {
            data["command"] = json!(command);
            data["error"] = json!(error);
        }
        self.stream.semantic(kind, &data);
        self.push(kind, data);
    }
}

fn split(value: &[u8], separator: u8) -> (&[u8], Option<&[u8]>) {
    match value.iter().position(|byte| *byte == separator) {
        Some(index) => (&value[..index], Some(&value[index + 1..])),
        None => (value, None),
    }
}

fn unescape(value: &[u8]) -> Option<Cow<'_, [u8]>> {
    if !value.contains(&b'\\') {
        return Some(Cow::Borrowed(value));
    }
    let mut decoded = Vec::with_capacity(value.len());
    decode(value, |byte| decoded.push(byte))?;
    Some(Cow::Owned(decoded))
}

fn decode(value: &[u8], mut emit: impl FnMut(u8)) -> Option<()> {
    let mut bytes = value.iter().copied();
    while let Some(byte) = bytes.next() {
        if byte != b'\\' {
            emit(byte);
            continue;
        }
        match bytes.next()? {
            b'\\' => emit(b'\\'),
            b'x' => {
                let high = (bytes.next()? as char).to_digit(16)?;
                let low = (bytes.next()? as char).to_digit(16)?;
                emit((high * 16 + low) as u8);
            }
            _ => return None,
        }
    }
    Some(())
}
