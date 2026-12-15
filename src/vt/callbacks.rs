use super::{Effects, color_scheme, optional_text};
use crate::{Event as IntelligenceEvent, Result, intelligence::native};
use libghostty_vt::{
    Terminal,
    effect::{
        ClipboardLocation, ClipboardMime, ClipboardReadError, ClipboardReplyContent,
        ClipboardWriteError, ProgressState, SemanticPromptKind, UnknownSequence,
    },
};
use serde_json::json;
use std::{cell::RefCell, rc::Rc};

pub fn callbacks(
    terminal: &mut Terminal<'static, 'static>,
    effects: &Rc<RefCell<Effects>>,
    input: Rc<crate::transport::Outbound>,
) -> Result<()> {
    let replies = effects.clone();
    terminal
        .on_pty_write(move |_, bytes| {
            if bytes.is_empty() {
                return;
            }
            let (explicit_paste, failed) = {
                let state = replies.borrow();
                (state.explicit_paste, state.reply_error.is_some())
            };
            if failed {
                return;
            }
            let result = if explicit_paste {
                input.submit(bytes)
            } else {
                input.report(bytes)
            };
            #[cfg(feature = "recording")]
            if explicit_paste
                && result.is_ok()
                && let Some(recorder) = &mut replies.borrow_mut().recording
            {
                recorder.input(bytes);
            }
            if let Err(error) = result {
                let mut state = replies.borrow_mut();
                state.reply_error = Some(error.clone());
                state.push("error", json!({"error":error}));
            }
        })
        .map_err(|e| e.to_string())?;
    let bells = effects.clone();
    terminal
        .on_bell(move |_| {
            let mut state = bells.borrow_mut();
            state.apply_intelligence(IntelligenceEvent::Bell);
            state.push("bell", json!({}));
        })
        .map_err(|e| e.to_string())?;
    let titles = effects.clone();
    terminal
        .on_title_changed(move |term| {
            if let Ok(title) = term.title() {
                let mut state = titles.borrow_mut();
                state.apply_intelligence(IntelligenceEvent::Title(title));
                state.push(
                    "title_changed",
                    json!({"title":String::from_utf8_lossy(title)}),
                );
            }
        })
        .map_err(|e| e.to_string())?;
    let directories = effects.clone();
    terminal
        .on_pwd_changed(move |term| {
            if let Ok(cwd) = term.pwd() {
                let mut state = directories.borrow_mut();
                state.apply_intelligence(IntelligenceEvent::Cwd(cwd));
                state.push("cwd_changed", json!({"cwd":optional_text(cwd)}));
                state.cwd_changed = Some(optional_text(cwd));
            }
        })
        .map_err(|e| e.to_string())?;
    let commands = effects.clone();
    terminal
        .on_semantic_prompt(move |term, event| {
            let kind = match event.kind() {
                Ok(SemanticPromptKind::PromptStart) => "prompt_start",
                Ok(SemanticPromptKind::InputStart) => "input_start",
                Ok(SemanticPromptKind::OutputStart) => "output_start",
                Ok(SemanticPromptKind::CommandEnd) => "command_end",
                _ => return,
            };
            let mut state = commands.borrow_mut();
            let Some(marker @ IntelligenceEvent::Shell { phase, .. }) = native::shell(event) else {
                return;
            };
            #[cfg(feature = "automation")]
            if matches!(
                phase,
                crate::ShellPhase::PromptStart | crate::ShellPhase::InputStart
            ) {
                state.prompt_revision = state.prompt_revision.wrapping_add(1);
                if matches!(
                    marker,
                    IntelligenceEvent::Shell {
                        phase: crate::ShellPhase::PromptStart,
                        prompt_kind: None | Some(crate::ShellPromptKind::Primary),
                        ..
                    }
                ) {
                    state.prompt_start_revision = state.prompt_start_revision.wrapping_add(1);
                }
            }
            let previous = state.intelligence.revision();
            state.apply_intelligence(marker);
            if phase == crate::ShellPhase::PromptStart && state.intelligence.revision() != previous
            {
                let prompt = state.intelligence.prompts().next_back().copied();
                if let Some(prompt) = prompt
                    && prompt.revision == state.intelligence.revision()
                    && let Err(error) = state.output_marks.observe_prompt(term, prompt)
                {
                    state.push(
                        "error",
                        json!({"error":format!("tracking prompt: {error}")}),
                    );
                }
            }
            if matches!(
                phase,
                crate::ShellPhase::OutputStart | crate::ShellPhase::CommandEnd
            ) && let Some(record) = state.intelligence.latest_command().copied()
                && let Err(error) = state.output_marks.observe(term, record, phase)
            {
                state.push(
                    "error",
                    json!({"error":format!("tracking command output: {error}")}),
                );
            }
            state.push(
                kind,
                json!({
                    "command_reported":!event.command().is_empty(),
                    "exit_code":event.exit_code(),
                    "error_reported":!event.error().is_empty(),
                }),
            );
        })
        .map_err(|e| e.to_string())?;
    let programs = effects.clone();
    terminal
        .on_program_status(move |_, report| {
            if let Some(event) = native::program(report) {
                programs.borrow_mut().apply_intelligence(event);
            }
        })
        .map_err(|e| e.to_string())?;
    // Ghostty owns framing, cancellation and ordering with all other effects.
    // Its limit includes the OSC number and first separator.
    terminal
        .set_unknown_max_bytes(16 * 1024)
        .map_err(|e| e.to_string())?;
    let reports = effects.clone();
    terminal
        .on_unknown_sequence(move |_, sequence| {
            let UnknownSequence::Osc {
                content,
                terminator,
                truncated: false,
                ..
            } = sequence
            else {
                return;
            };
            let mut state = reports.borrow_mut();
            #[cfg(feature = "pty")]
            let resume_report = state.resume.is_some()
                && (content.starts_with(b"7577;") || content.starts_with(b"88;"));
            #[cfg(not(feature = "pty"))]
            let resume_report = false;
            if terminator == libghostty_vt::osc::Terminator::Bel {
                state.extension(content);
            } else if content.starts_with(b"3008;") || content.starts_with(b"26;") || resume_report
            {
                state.pending_extension.extend_from_slice(content);
            }
        })
        .map_err(|e| e.to_string())?;
    let resets = effects.clone();
    terminal
        .on_reset(move |_| {
            let mut state = resets.borrow_mut();
            state.apply_intelligence(IntelligenceEvent::Reset);
            state.output_marks = Default::default();
            // Native reset does not emit title/pwd callbacks.
            state.cwd_changed = Some(None);
        })
        .map_err(|e| e.to_string())?;
    let clipboard_reads = effects.clone();
    terminal
        .on_clipboard_read(move |_, request| {
            let mimes: Vec<_> = request.mimes().collect();
            let result = {
                let mut state = clipboard_reads.borrow_mut();
                if !state.clipboard_read {
                    Err(ClipboardReadError::Denied)
                } else if let Some(provider) = state.clipboard_provider.as_mut() {
                    provider.read(request.location(), &mimes, request.list())
                } else {
                    Err(ClipboardReadError::Unsupported)
                }
            };
            let status = match &result {
                Ok(_) => "success",
                Err(ClipboardReadError::Denied) => "denied",
                Err(ClipboardReadError::Unsupported) => "unsupported",
                Err(ClipboardReadError::Busy) => "busy",
                Err(_) => "error",
            };
            clipboard_reads.borrow_mut().push("clipboard_request", json!({
            "operation":"read", "location":clipboard_location(request.location()), "status":status,
            "mime_count":mimes.len(), "list":request.list(),
        }));
            match result {
                Ok(data) => {
                    let contents: Vec<_> = data
                        .contents
                        .iter()
                        .map(|item| ClipboardReplyContent::new(&item.mime, &item.data))
                        .collect();
                    let available: Vec<_> = data
                        .available_mimes
                        .iter()
                        .map(|mime| ClipboardMime::new(mime))
                        .collect();
                    request
                        .reply(Ok(&contents))
                        .with_available_mimes(&available)
                        .finish();
                }
                Err(error) => request.reply(Err(error)).finish(),
            }
        })
        .map_err(|e| e.to_string())?;
    let clipboard_writes = effects.clone();
    terminal
        .on_clipboard_write(move |_, request| {
            let contents: Vec<_> = request.contents().collect();
            let bytes = contents
                .iter()
                .map(|content| content.data.len())
                .sum::<usize>();
            let result = {
                let mut state = clipboard_writes.borrow_mut();
                if !state.clipboard_write {
                    Err(ClipboardWriteError::Denied)
                } else if let Some(provider) = state.clipboard_provider.as_mut() {
                    provider.write(request.location(), &contents)
                } else {
                    Err(ClipboardWriteError::Unsupported)
                }
            };
            let status = match result {
                Ok(()) => "success",
                Err(ClipboardWriteError::Denied) => "denied",
                Err(ClipboardWriteError::Unsupported) => "unsupported",
                Err(ClipboardWriteError::Busy) => "busy",
                Err(ClipboardWriteError::InvalidData) => "invalid_data",
                Err(_) => "error",
            };
            clipboard_writes.borrow_mut().push("clipboard_request", json!({
            "operation":"write", "location":clipboard_location(request.location()), "status":status,
            "mime_count":contents.len(), "bytes":bytes,
        }));
            request.reply(result).finish();
        })
        .map_err(|e| e.to_string())?;
    let notifications = effects.clone();
    terminal
        .on_desktop_notification(move |_, notification| {
            let mut state = notifications.borrow_mut();
            state.apply_intelligence(IntelligenceEvent::Notification {
                title: notification.title(),
                body: notification.body(),
            });
            state.push(
                "notification",
                json!({
                    "title":String::from_utf8_lossy(notification.title()),
                    "body":String::from_utf8_lossy(notification.body()),
                    "truncated":false,
                }),
            );
        })
        .map_err(|e| e.to_string())?;
    let progress = effects.clone();
    terminal
        .on_progress_report(move |_, report| {
            let state = match report.state() {
                Ok(ProgressState::Remove) => "remove",
                Ok(ProgressState::Set) => "set",
                Ok(ProgressState::Error) => "error",
                Ok(ProgressState::Indeterminate) => "indeterminate",
                Ok(ProgressState::Pause) => "pause",
                _ => return,
            };
            let mut effects = progress.borrow_mut();
            if let Some(event) = native::progress(report) {
                effects.apply_intelligence(event);
            }
            effects.push(
                "progress",
                json!({"state":state,"progress":report.progress()}),
            );
        })
        .map_err(|e| e.to_string())?;
    terminal
        .on_xtversion(|_| Some(concat!("terminal-engine ", env!("CARGO_PKG_VERSION"))))
        .map_err(|e| e.to_string())?;
    terminal
        .on_enquiry(|_| Some("terminal-engine"))
        .map_err(|e| e.to_string())?;
    terminal
        .on_device_attributes(|_| None)
        .map_err(|e| e.to_string())?;
    terminal
        .on_color_scheme(color_scheme)
        .map_err(|e| e.to_string())?;
    terminal
        .on_size(|term| {
            let columns = term.cols().ok()?;
            let rows = term.rows().ok()?;
            Some(libghostty_vt::report::SizeReportSize {
                columns,
                rows,
                cell_width: term.width_px().ok()? / u32::from(columns.max(1)),
                cell_height: term.height_px().ok()? / u32::from(rows.max(1)),
            })
        })
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn clipboard_location(location: ClipboardLocation) -> &'static str {
    match location {
        ClipboardLocation::Standard => "standard",
        ClipboardLocation::Selection => "selection",
        ClipboardLocation::Primary => "primary",
    }
}
