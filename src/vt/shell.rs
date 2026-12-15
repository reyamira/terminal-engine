//! Shell protocol normalization after native framing and cancellation.
use std::borrow::Cow;

use libghostty_vt::Terminal;
use serde_json::json;

use super::Effects;
use crate::{Event, SemanticCapture, ShellPhase, ShellProtocol};

pub(super) fn osc633(state: &mut Effects, term: &Terminal<'_, '_>, body: &[u8]) {
    if state.semantic_capture == SemanticCapture::Disabled {
        return;
    }
    let (action, rest) = split(body, b';');
    let phase = match action {
        b"A" if rest.is_none() => ShellPhase::PromptStart,
        b"B" if rest.is_none() => ShellPhase::InputStart,
        b"C" if rest.is_none() => ShellPhase::OutputStart,
        b"D" => ShellPhase::CommandEnd,
        b"E" if rest.is_some() => ShellPhase::CommandLine,
        b"P" => {
            let Some((name, Some(value))) = rest.map(|rest| split(rest, b'=')) else {
                return;
            };
            if !matches!(name, b"Cwd" | b"IsWindows" | b"HasRichCommandDetection") {
                return;
            }
            let Some(value) = unescape(value) else { return };
            state.apply_intelligence(Event::ShellProperty {
                name,
                value: &value,
            });
            if name == b"Cwd" {
                state.cwd_changed = Some(Some(crate::display_text(&value)));
            }
            return;
        }
        _ => return,
    };
    let exit_code = if phase == ShellPhase::CommandEnd {
        match rest {
            Some(value) => match std::str::from_utf8(value)
                .ok()
                .and_then(|value| value.parse::<i32>().ok())
            {
                Some(code) => Some(code),
                None => return,
            },
            None => None,
        }
    } else {
        None
    };
    let command_reported = if phase == ShellPhase::CommandLine {
        let (command, _) = split(rest.unwrap(), b';');
        if decode(command, |_| {}).is_none() {
            return;
        }
        !command.is_empty()
    } else if phase == ShellPhase::OutputStart {
        state.intelligence.shell_signal().is_some_and(|shell| {
            shell.protocol == ShellProtocol::Osc633
                && shell.phase == ShellPhase::CommandLine
                && shell.command_reported
        })
    } else {
        false
    };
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
        b"",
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
            && let Err(error) = self.output_marks.observe(term, record, phase)
        {
            self.push(
                "error",
                json!({"error":format!("tracking command output: {error}")}),
            );
        }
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
