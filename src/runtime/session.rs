#[cfg(feature = "recording")]
mod capture;
#[cfg(feature = "render-gpu")]
pub(crate) mod cell_anchor;
pub(crate) mod commands;
mod continuation;
pub use continuation::{CheckpointContinuation, CheckpointContinuationLimits};
#[cfg(feature = "automation")]
mod automation;
mod image_delivery;
mod input;
pub use image_delivery::{AcquiredImage, ImageTransfer};
mod inspection;
mod launch;
mod lifecycle;
mod shutdown;
pub use shutdown::{ShutdownOptions, ShutdownOutcome, ShutdownSignalMode};
mod render;
pub(crate) mod resources;
mod selection;
mod stream;
pub(crate) mod transport;
pub(crate) mod view;
use crate::Event as IntelligenceEvent;
#[cfg(feature = "pty")]
use crate::pty;
use crate::{HostTransport, PtySize, SessionId, SessionMode, transport::Outbound};
use crate::{
    Result,
    model::{
        CursorDefaults, EventBatch, GestureOptions, KeyboardOptions, SessionInfo, SessionOptions,
    },
    vt,
};
use libghostty_vt::{
    Terminal,
    key::{Encoder, Event},
    mouse,
    render::RenderState,
    screen::Screen,
    search::{MatchBuffer, Search},
    selection::gesture,
};
use selection::{format_selection, selection_match};
use serde_json::json;
use std::{
    cell::RefCell,
    io::{self, Write},
    rc::Rc,
};
use web_time::Instant;

pub(crate) fn temporary_file() -> io::Result<std::fs::File> {
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    let file = tempfile::tempfile()?;
    // Unix exposes a link count. On Windows tempfile opens with exclusive
    // sharing and delete-on-close instead of unlinking an open file.
    #[cfg(unix)]
    if file.metadata()?.nlink() != 0 {
        return Err(io::Error::other("terminal spool file is not anonymous"));
    }
    Ok(file)
}

/// A session owns its VT and optional PTY on one engine thread.
/// Replayed VT state never impersonates a running process.
///
/// # Choose an owner
///
/// - Use `Session::spawn` for a shell or `Session::spawn_command` for a literal
///   command (`pty`). For several processes, use [`crate::Scheduler`].
/// - Use [`Self::attach`] with a [`crate::HostTransport`] when the host owns I/O.
/// - Use [`Self::replay`] and [`Self::feed`] to inspect bytes without a process.
///
/// # Work with a live session
///
/// Send input with [`Self::send`]. Delivery does not prove command success.
/// Read the active screen with [`Self::screen_text`], or create a [`Self::view`]
/// for independent scrolling, selection and presentation. Use [`Self::intelligence`]
/// for explicit activity reports, never as authorization.
///
/// Keep servicing output after process exit. Check [`Self::termination`] and
/// final output drainage separately. With `pty`, use `request_shutdown` in
/// an event loop or `shutdown_and_drain` when the owner can block.
///
/// # Optional capabilities
///
/// Choose retention budgets in [`SessionOptions`] before accepting untrusted
/// output. Enable `automation` for waits, `document` for command history,
/// `recording` for capture or `persistence` for checkpoints. A checkpoint
/// restores terminal state, not the process or its permissions.
pub struct Session {
    id: SessionId,
    resources: resources::ResourceCounters,
    views: view::ViewFeed,
    outbound: Rc<Outbound>,
    reply_policy: crate::ReplyPolicy,
    title_report_enabled: bool,
    terminal: Terminal<'static, 'static>,
    native_render: RenderState<'static>,
    renderer: vt::Renderer,
    #[cfg(feature = "pty")]
    pty: Option<pty::Pty>,
    effects: Rc<RefCell<vt::Effects>>,
    encoder: Encoder<'static>,
    key_event: Event<'static>,
    keyboard_options: KeyboardOptions,
    cursor_defaults: CursorDefaults,
    mouse_encoder: mouse::Encoder<'static>,
    mouse_event: mouse::Event<'static>,
    mouse_buttons: u8,
    interaction_owner: Option<SessionId>,
    encoded: Vec<u8>,
    gesture: gesture::Gesture<'static>,
    gesture_owner: Option<SessionId>,
    gesture_options: GestureOptions,
    search: Search<'static>,
    match_buffer: MatchBuffer,
    clock: Instant,
    animation_due: Option<u64>,
    columns: u32,
    rows: u32,
    cell_width: u32,
    cell_height: u32,
    revision: u64,
    output_revision: u64,
    #[cfg(feature = "automation")]
    last_output: Option<Instant>,
    #[cfg(any(
        feature = "native-offscreen",
        feature = "render-cpu",
        feature = "render-gpu"
    ))]
    pub(crate) gpu_activity: u64,
    title: String,
    cwd: Option<String>,
    scrollback_rows: u32,
    viewport_offset: u32,
    alternate_screen: bool,
    exit_code: Option<i32>,
    exit_finalized: bool,
    pending: bool,
    force_frame: bool,
    #[cfg(feature = "pty")]
    shutdown: Option<pty::Shutdown>,
}

impl Session {
    pub fn id(&self) -> SessionId {
        self.id
    }

    /// Effective local Kitty image grants and budget, read from native state.
    /// Scheduler limits and replay restrictions are reflected in this report.
    pub fn graphics_capabilities(&self) -> Result<crate::GraphicsCapabilities> {
        vt::graphics_capabilities(&self.terminal)
    }

    /// Applied host policy with native clipboard and image limits and grants.
    /// Write-only title policy is retained after successful native configuration.
    pub fn terminal_policy(&self) -> Result<crate::TerminalPolicy> {
        let graphics = self.graphics_capabilities()?;
        let effects = self.effects.borrow();
        Ok(crate::TerminalPolicy {
            semantic_capture: effects.semantic_capture,
            reply_policy: self.reply_policy,
            title_report_enabled: self.title_report_enabled,
            clipboard: crate::ClipboardPolicy {
                read: effects.clipboard_read,
                write: effects.clipboard_write,
                write_max_bytes: self.terminal.clipboard_write_max_bytes()?,
            },
            images: crate::ImagePolicy {
                storage_limit: Some(graphics.image_storage_limit),
                file_access: graphics.file_access,
                temp_file_access: graphics.temp_file_access,
                shared_memory_access: graphics.shared_memory_access,
            },
        })
    }

    #[cfg(any(feature = "render-cpu", feature = "render-gpu"))]
    pub(crate) fn render_sync_metadata(
        &mut self,
    ) -> Result<crate::render_core::sync::SyncMetadata> {
        self.refresh()?;
        crate::render_core::sync::SyncMetadata::native(&self.terminal)
    }

    #[cfg(any(feature = "render-cpu", feature = "render-gpu"))]
    pub(crate) fn release_render_sync(&mut self) -> Result<()> {
        self.terminal
            .set_mode(libghostty_vt::mode::Mode::SYNC_OUTPUT, false)?;
        self.force_changed();
        self.refresh()?;
        Ok(())
    }

    #[cfg(feature = "accessibility")]
    pub(crate) fn with_terminal<R>(
        &self,
        visitor: impl FnOnce(&Terminal<'_, '_>) -> Result<R>,
    ) -> Result<R> {
        self.check_reply()?;
        visitor(&self.terminal)
    }

    #[cfg(feature = "accessibility")]
    pub(crate) fn accessibility_select_native(
        &mut self,
        revision: u64,
        selection: Option<crate::accessibility::NativeSelection>,
    ) -> Result<()> {
        if self.revision != revision {
            return Err(crate::Error::new(
                crate::ErrorKind::Rejected,
                "stale accessibility revision",
            ));
        }
        self.check_reply()?;
        crate::accessibility::set_native_selection(&self.terminal, selection)?;
        self.force_changed();
        self.refresh()?;
        Ok(())
    }

    /// The observed process outcome. Output may still be pending after termination.
    pub fn termination(&self) -> Option<crate::ProcessTermination> {
        self.outbound.termination()
    }

    pub fn mode(&self) -> SessionMode {
        match &*self.outbound {
            #[cfg(feature = "pty")]
            Outbound::Owned(..) => SessionMode::Owned,
            Outbound::Attached { .. } => SessionMode::Attached,
            Outbound::Replay => SessionMode::Replay,
        }
    }

    fn check_reply(&self) -> Result<()> {
        #[cfg(feature = "pty")]
        if let Some(pty) = &self.pty {
            if self.effects.borrow().stream.tracks_delivery() {
                self.effects
                    .borrow_mut()
                    .stream
                    .delivered(pty.take_delivery(true));
            }
            pty.check_error()?;
        }
        self.effects.borrow().check_error()?;
        self.effects.borrow_mut().stream.check()?;
        match self.effects.borrow_mut().reply_error.take() {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    fn changed(&mut self) {
        self.pending = true;
        // Kitty animation ticks change the frame revision, not input/output
        // activity. They must not keep postponing cursor blink deadlines.
        #[cfg(any(
            feature = "native-offscreen",
            feature = "render-cpu",
            feature = "render-gpu"
        ))]
        {
            self.gpu_activity = self.gpu_activity.wrapping_add(1);
        }
    }

    fn force_changed(&mut self) {
        self.force_frame = true;
        self.changed();
    }

    fn refresh(&mut self) -> Result<bool> {
        self.check_reply()?;
        let now = self.clock.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
        if self.animation_due.is_some_and(|due| now >= due) {
            self.pending = true;
        }
        let termination = self.termination();
        let exit = termination.map(crate::ProcessTermination::exit_code);
        let exit_changed = exit != self.exit_code;
        if exit_changed && let Some(status) = termination {
            self.effects.borrow_mut().stream.exit(status);
        }
        // Reaping the child does not end the byte stream. Closing the parser's
        // command and context stacks early can split the last OSC 133/3008 pair.
        // EOF can also arrive on its own, without making another frame pending.
        let finish_reports = exit.filter(|_| !self.exit_finalized);
        let streaming = self.effects.borrow().stream.active() && self.mode() != SessionMode::Replay;
        let drained = (streaming || finish_reports.is_some()) && self.output_drained();
        if streaming && drained {
            self.effects.borrow_mut().stream.drained();
        }
        if drained && let Some(code) = finish_reports {
            self.effects
                .borrow_mut()
                .apply_intelligence(IntelligenceEvent::Exited(code));
            self.exit_finalized = true;
        } else if !self.pending && !exit_changed {
            self.effects.borrow_mut().stream.check()?;
            return Ok(false);
        }
        if exit_changed {
            self.exit_code = exit;
            #[cfg(feature = "recording")]
            if let Some(code) = exit
                && let Some(recorder) = &mut self.effects.borrow_mut().recording
            {
                recorder.exited(code);
            }
            self.effects
                .borrow_mut()
                .push("exit", json!({"exit_code":exit, "termination":termination}));
        }
        self.animation_due = self.terminal.kitty_graphics()?.tick_animation(now)?;
        let title = self.terminal.title()?;
        if self.title.as_bytes() != title {
            self.title.clear();
            self.title.push_str(&String::from_utf8_lossy(title));
        }
        if let Some(cwd) = self.effects.borrow_mut().cwd_changed.take() {
            self.cwd = cwd;
        }
        let scrollbar = self.terminal.scrollbar()?;
        self.scrollback_rows = u32::try_from(self.terminal.scrollback_rows()?)
            .map_err(|_| "scrollback row count exceeds native coordinate range")?;
        self.viewport_offset = u32::try_from(
            scrollbar
                .total
                .saturating_sub(scrollbar.len)
                .saturating_sub(scrollbar.offset),
        )
        .map_err(|_| "viewport offset exceeds native coordinate range")?;
        let alternate = self.terminal.active_screen()? == Screen::Alternate;
        let screen_changed = alternate != self.alternate_screen;
        self.alternate_screen = alternate;
        if self.effects.borrow().semantic_capture != crate::SemanticCapture::Disabled {
            let modes = self.input_modes()?;
            self.effects
                .borrow_mut()
                .intelligence
                .observe_application_state(crate::InteractiveApplicationState {
                    alternate_screen: modes.alternate_screen,
                    mouse_tracking: modes.mouse_tracking,
                    bracketed_paste: modes.bracketed_paste,
                    focus_events: modes.focus_events,
                    application_cursor_keys: modes.cursor_keys,
                    application_keypad: modes.keypad_keys,
                });
        }
        self.revision = self.revision.wrapping_add(1);
        self.renderer.update(
            &self.terminal,
            &mut self.native_render,
            vt::RenderUpdate {
                revision: self.revision,
                force: self.force_frame,
                screen_changed,
                ..Default::default()
            },
        )?;
        self.force_frame = false;
        self.pending = false;
        self.effects.borrow_mut().stream.check()?;
        Ok(true)
    }

    /// Current terminal revision, without allocating an inspection report.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn info(&self) -> SessionInfo {
        let exit_code = self.outbound.exit_code();
        SessionInfo {
            id: self.id,
            kind: match self.mode() {
                SessionMode::Owned => "live",
                SessionMode::Attached => "attached",
                SessionMode::Replay => "replay",
            },
            #[cfg(feature = "pty")]
            pid: self.pty.as_ref().map(|pty| pty.pid),
            #[cfg(not(feature = "pty"))]
            pid: None,
            alive: self.mode() != SessionMode::Replay && exit_code.is_none(),
            exit_code,
            columns: self.columns,
            rows: self.rows,
            cell_width: self.cell_width,
            cell_height: self.cell_height,
            revision: self.revision,
            title: self.title.clone(),
            cwd: self.cwd.clone(),
            scrollback_rows: self.scrollback_rows,
            viewport_offset: self.viewport_offset,
            alternate_screen: self.alternate_screen,
            image_count: self.renderer.images.image_count,
            synchronized_output: self.renderer.frame.synchronized_output,
            mouse_shape: self.renderer.frame.mouse_shape,
            preedit: self.renderer.frame.preedit.clone(),
            placement_count: self.renderer.frame.placements.len(),
        }
    }

    /// Live output and intelligence revisions, independent of painting and replay feed.
    pub fn activity_revisions(&self) -> (u64, u64) {
        (
            self.output_revision,
            self.effects.borrow().intelligence.revision(),
        )
    }

    /// Only revisioned signals belong on the change stream. An OS foreground
    /// query is a point-in-time observation, not a subscribed process monitor.
    pub fn activity_intelligence(&self) -> crate::TerminalIntelligence {
        let mut snapshot = self.effects.borrow().intelligence.snapshot();
        snapshot.replay = self.mode() == SessionMode::Replay;
        snapshot
    }

    /// Change retained evidence capacity without granting capture or remote access.
    pub fn set_intelligence_retention(&mut self, policy: crate::IntelligenceRetention) {
        self.set_semantic_timeline_capacity(policy.timeline_capacity);
        let mut effects = self.effects.borrow_mut();
        let vt::Effects {
            output_marks,
            intelligence,
            ..
        } = &mut *effects;
        intelligence.set_retention_policy(policy);
        output_marks.retain_history(intelligence.command_history());
    }

    pub fn intelligence_retention(&self) -> crate::IntelligenceRetention {
        self.effects.borrow().intelligence.retention_policy()
    }
    /// Opt in to local structured history. Zero disables capture and releases retention.
    /// Capacity is host-selected; no output bytes are stored.
    /// Capture does not grant remote access or restore observations from checkpoints.
    pub fn set_semantic_timeline_capacity(&mut self, capacity: usize) {
        let was_enabled = self.semantic_timeline_capacity() != 0;
        self.effects
            .borrow_mut()
            .intelligence
            .set_semantic_timeline_capacity(capacity);
        if !was_enabled && self.semantic_timeline_capacity() != 0 {
            let mode = self.mode();
            let exit_code = self.outbound.exit_code();
            self.effects
                .borrow_mut()
                .intelligence
                .observe_process_state(mode, exit_code);
            self.pending = true;
        }
    }

    pub fn semantic_timeline_capacity(&self) -> usize {
        self.effects
            .borrow()
            .intelligence
            .semantic_timeline_capacity()
    }

    /// Read observations after a timeline cursor, not a signal or frame revision.
    /// Sources identify reports, not trust. `gap` includes time with capture disabled.
    pub fn semantic_timeline(&self, after: u64) -> crate::SemanticTimelineBatch {
        self.effects.borrow().intelligence.semantic_timeline(after)
    }

    /// Read a bounded page without copying the rest of the retained observations.
    /// Zero returns current retention metadata; no observations are copied.
    pub fn semantic_timeline_bounded(
        &self,
        after: u64,
        limit: usize,
    ) -> crate::SemanticTimelineBatch {
        self.effects
            .borrow()
            .intelligence
            .semantic_timeline_bounded(after, limit)
    }

    /// Bounded structured observations, independent of event-journal retention.
    pub fn signal_transitions(&self, after: u64) -> crate::SignalTransitionBatch {
        self.effects.borrow().intelligence.signal_transitions(after)
    }

    /// Inspect retained transitions without copying their data.
    pub fn signal_transition_matches(
        &self,
        after: u64,
        predicate: impl FnMut(&crate::SignalTransition) -> bool,
    ) -> crate::SignalMatch {
        self.effects
            .borrow()
            .intelligence
            .signal_transition_matches(after, predicate)
    }

    /// Inspect explicit reports without inheritance resolution or an OS process query.
    pub fn signal_matches(
        &self,
        predicate: impl FnOnce(&crate::TerminalIntelligence) -> bool,
    ) -> bool {
        self.effects.borrow().intelligence.signal_matches(predicate)
    }

    /// Current signals only. Restoring a VT snapshot never restores these reports.
    pub fn intelligence(&self) -> crate::TerminalIntelligence {
        let snapshot = self.activity_intelligence();
        #[cfg(feature = "pty")]
        if let Some(pty) = self.pty.as_ref().filter(|_| self.is_alive()) {
            return crate::TerminalIntelligence {
                foreground: pty.foreground(),
                ..snapshot
            };
        }
        snapshot
    }

    /// Time of the latest nonempty input to the parser, not the latest repaint.
    #[cfg(feature = "automation")]
    pub fn last_output_at(&self) -> Option<Instant> {
        self.last_output
    }

    /// Counts explicit primary prompt starts, even when their fields repeat.
    #[cfg(feature = "automation")]
    pub(crate) fn prompt_start_revision(&self) -> u64 {
        self.effects.borrow().prompt_start_revision
    }

    /// Counts both prompt starts and transitions to shell input.
    #[cfg(feature = "automation")]
    pub fn prompt_revision(&self) -> u64 {
        self.effects.borrow().prompt_revision
    }

    /// Primary prompt evidence survives input phases, not secondary or output phases.
    #[cfg(feature = "automation")]
    pub(crate) fn primary_prompt(&self) -> Option<bool> {
        self.effects.borrow().intelligence.primary_prompt()
    }

    /// True when native shell integration places the cursor at a prompt or its input.
    pub fn at_prompt(&self) -> Result<bool> {
        if self.signal_matches(|state| {
            state.shell.is_none()
                && (state.capabilities.osc133 == crate::CapabilityEvidence::Observed
                    || state.capabilities.osc633 == crate::CapabilityEvidence::Observed)
        }) {
            return Ok(false);
        }
        if let Some(shell) = self.effects.borrow().intelligence.shell_signal()
            && shell.protocol == crate::ShellProtocol::Osc633
        {
            return Ok(matches!(
                shell.phase,
                crate::ShellPhase::PromptStart
                    | crate::ShellPhase::InputStart
                    | crate::ShellPhase::CommandLine
            ));
        }
        self.terminal
            .is_cursor_at_prompt()
            .map_err(crate::Error::from)
    }

    pub fn events(&self, after: u64) -> Result<EventBatch> {
        self.effects.borrow_mut().events(after)
    }

    /// Latest journal cursor without allocating or reading retained events.
    pub fn event_cursor(&self) -> u64 {
        self.effects.borrow().event_cursor()
    }

    pub fn set_clipboard_provider(&mut self, provider: Box<dyn crate::ClipboardProvider>) {
        self.effects.borrow_mut().clipboard_provider = Some(provider);
    }

    /// Application OSC policy, not permission for explicit user clipboard actions.
    pub fn clipboard_read_enabled(&self) -> bool {
        self.effects.borrow().clipboard_read
    }

    /// Application OSC policy, not permission for explicit user clipboard actions.
    pub fn clipboard_write_enabled(&self) -> bool {
        self.effects.borrow().clipboard_write
    }
}

#[derive(Default)]
struct CheckedWriter {
    bytes: Vec<u8>,
}

impl Write for CheckedWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.bytes
            .try_reserve(bytes.len())
            .map_err(io::Error::other)?;
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests;
