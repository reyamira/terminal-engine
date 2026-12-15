mod inspection;
mod launch;
pub(crate) mod view;
use crate::Event as IntelligenceEvent;
use crate::{HostTransport, PtySize, SessionId, SessionMode, transport::Outbound};
use crate::{
    Result, images, input,
    model::{
        CellPosition, CursorDefaults, EventBatch, Frame, FrameOptions, GestureInput,
        GestureOptions, ImageResource, KeyAction, KeyInput, KeyboardOptions, MacosOptionAsAlt,
        MouseInput, PhysicalKey, ScrollNavigation, SearchMatch, SearchResult, SelectionInput,
        SessionInfo, SessionOptions, Theme, ThemeReport,
    },
    pty, vt,
};
use launch::Backend;
#[cfg(feature = "gpu-experiment")]
use libghostty_vt::offscreen::{
    GpuAppearance, GpuFontOptions, GpuFrame, GpuImeRect, GpuMetrics, GpuPixels, GpuRenderer,
};
use libghostty_vt::{
    Terminal,
    fmt::{Format, Formatter},
    key::{Action, Encoder, Event},
    mode::Mode,
    mouse,
    point::{Coordinate, Point, Space},
    screen::Screen,
    search::{MatchBuffer, Search},
    selection::{Selection, gesture},
    snapshot::Decoder,
    terminal::ScrollViewport,
};
use serde_json::json;
use std::{
    cell::RefCell,
    io::{self, Seek, Write},
    rc::Rc,
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

/// A session owns its VT and optional PTY on one engine thread.
/// Replayed VT state never impersonates a running process.
pub struct Session {
    id: SessionId,
    views: view::ViewFeed,
    outbound: Rc<Outbound>,
    terminal: Terminal<'static, 'static>,
    renderer: vt::Renderer,
    pty: Option<pty::Pty>,
    effects: Rc<RefCell<vt::Effects>>,
    encoder: Encoder<'static>,
    key_event: Event<'static>,
    keyboard_options: KeyboardOptions,
    cursor_defaults: CursorDefaults,
    mouse_encoder: mouse::Encoder<'static>,
    mouse_event: mouse::Event<'static>,
    mouse_buttons: u8,
    encoded: Vec<u8>,
    gesture: gesture::Gesture<'static>,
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
    #[cfg(feature = "gpu-experiment")]
    gpu_activity: u64,
    title: String,
    cwd: Option<String>,
    scrollback_rows: u32,
    viewport_offset: u32,
    alternate_screen: bool,
    exit_code: Option<i32>,
    pending: bool,
    force_frame: bool,
}

impl Session {
    /// Render the same native terminal. The lease borrows only the renderer.
    /// Call tick independently, including while consumers are paused or hidden.
    #[cfg(feature = "gpu-experiment")]
    pub fn render_gpu<'a>(&mut self, gpu: &'a mut GpuRenderer) -> Result<Option<GpuFrame<'a>>> {
        let metrics = gpu.metrics();
        if (self.cell_width, self.cell_height) != (metrics.width, metrics.height) {
            return Err("resize Session to the GPU font's cell metrics before rendering".into());
        }
        self.refresh()?;
        gpu.set_preedit(&self.renderer.frame.preedit)?;
        self.search
            .feed(&self.terminal)
            .map_err(|e| e.to_string())?;
        gpu.set_search(&self.terminal, Some(&self.search))?;
        let blinking = self.renderer.frame.cursor.blink && self.renderer.frame.cursor.visible;
        gpu.render(
            &mut self.terminal,
            &mut self.renderer.native,
            blinking,
            self.gpu_activity,
        )
    }

    /// Optional screenshot readback, separate from leased GPU presentation.
    #[cfg(feature = "gpu-experiment")]
    pub fn capture_gpu<'a>(&mut self, gpu: &'a mut GpuRenderer) -> Result<GpuPixels<'a>> {
        drop(self.render_gpu(gpu)?);
        gpu.readback()
    }

    /// Change native fonts and physical DPI, then resize VT and any running PTY.
    /// The grid keeps its current column and row count.
    #[cfg(feature = "gpu-experiment")]
    pub fn set_gpu_font(
        &mut self,
        gpu: &mut GpuRenderer,
        options: &GpuFontOptions,
    ) -> Result<GpuMetrics> {
        let grid = (self.columns, self.rows);
        self.set_gpu_font_with_grid(gpu, options, |_| Ok(grid))
    }

    /// Measure the font, then apply one final grid and pixel geometry.
    /// The callback computes the grid without mutating the terminal or renderer.
    #[cfg(feature = "gpu-experiment")]
    pub fn set_gpu_font_with_grid(
        &mut self,
        gpu: &mut GpuRenderer,
        options: &GpuFontOptions,
        grid: impl FnOnce(GpuMetrics) -> Result<(u32, u32)>,
    ) -> Result<GpuMetrics> {
        let previous = (gpu.font_options() != options).then(|| gpu.font_options().clone());
        let geometry = (self.columns, self.rows, self.cell_width, self.cell_height);
        let measured = gpu.set_font(options)?;
        let result = grid(measured).and_then(|(columns, rows)| {
            self.resize(columns, rows, measured.width, measured.height)
        });
        if let Err(error) = result {
            // A callback error after committed geometry must keep its matching font.
            if geometry != (self.columns, self.rows, self.cell_width, self.cell_height) {
                return Err(error);
            }
            if let Some(previous) = previous {
                return match gpu.set_font(&previous) {
                    Ok(_) => Err(error),
                    Err(rollback) => Err(format!("{error}; restoring GPU font failed: {rollback}")),
                };
            }
            return Err(error);
        }
        Ok(measured)
    }

    /// Resize using measured physical GPU cells, not logical frontend pixels.
    #[cfg(feature = "gpu-experiment")]
    pub fn resize_to_gpu(&mut self, gpu: &GpuRenderer, columns: u32, rows: u32) -> Result<()> {
        let measured = gpu.metrics();
        self.resize(columns, rows, measured.width, measured.height)
    }

    #[cfg(feature = "gpu-experiment")]
    pub fn set_gpu_appearance(
        &mut self,
        gpu: &mut GpuRenderer,
        appearance: &GpuAppearance,
    ) -> Result<()> {
        gpu.set_appearance(appearance)
    }

    /// Physical texture-relative candidate-window anchor. The frontend supplies
    /// the host window transform and communicates with the OS input method.
    #[cfg(feature = "gpu-experiment")]
    pub fn gpu_ime_rect(&mut self, gpu: &mut GpuRenderer) -> Result<Option<GpuImeRect>> {
        let measured = gpu.metrics();
        if (self.cell_width, self.cell_height) != (measured.width, measured.height) {
            return Err(
                "resize Session to the GPU font's cell metrics before querying geometry".into(),
            );
        }
        self.refresh()?;
        gpu.set_preedit(&self.renderer.frame.preedit)?;
        gpu.ime_rect(&mut self.terminal, &mut self.renderer.native)
    }

    /// Earliest scheduled cursor or Kitty animation wake. PTY output wakes
    /// remain the engine's responsibility; this method does not poll a PTY.
    #[cfg(feature = "gpu-experiment")]
    pub fn gpu_deadline(&self, gpu: &GpuRenderer) -> Option<Instant> {
        let animation = self
            .animation_due
            .and_then(|ms| self.clock.checked_add(Duration::from_millis(ms)));
        match (animation, gpu.next_deadline()) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    pub fn id(&self) -> SessionId {
        self.id
    }

    pub fn mode(&self) -> SessionMode {
        match &*self.outbound {
            Outbound::Owned(..) => SessionMode::Owned,
            Outbound::Attached { .. } => SessionMode::Attached,
            Outbound::Replay => SessionMode::Replay,
        }
    }

    /// Restore source geometry and VT state under the caller's current policy.
    /// Native restore evicts older images when the chosen budget cannot hold them.
    pub fn restore(bytes: &[u8], options: SessionOptions) -> Result<Self> {
        if bytes.is_empty() {
            return Err("snapshot must not be empty".into());
        }
        vt::png_setup()?;
        let mut decoder = Decoder::new_buf(bytes).map_err(|e| e.to_string())?;
        decoder
            .set_retain_continuation(true)
            .map_err(|e| e.to_string())?;
        decoder
            .set_compress_history_enabled(true)
            .map_err(|e| e.to_string())?;
        decoder
            .set_kitty_image_storage_limit(options.image_storage_limit)
            .map_err(|e| e.to_string())?;
        let mut terminal: Terminal<'static, 'static> =
            decoder.decode().map_err(|e| e.to_string())?;
        let columns = u32::from(terminal.cols().map_err(|e| e.to_string())?);
        let rows = u32::from(terminal.rows().map_err(|e| e.to_string())?);
        let cell_width = terminal.width_px().map_err(|e| e.to_string())? / columns;
        let cell_height = terminal.height_px().map_err(|e| e.to_string())? / rows;
        validate_size(columns, rows, cell_width, cell_height)?;
        // Snapshot decoder restores only VT state, not host access policy.
        vt::configure(&mut terminal, &options)?;
        vt::apply_theme(&mut terminal, &options.theme)?;
        Self::from_terminal(
            terminal,
            Backend::Replay,
            cell_width,
            cell_height,
            None,
            &options,
            None,
        )
    }

    fn from_terminal(
        mut terminal: Terminal<'static, 'static>,
        backend: Backend,
        cell_width: u32,
        cell_height: u32,
        cwd: Option<String>,
        options: &SessionOptions,
        handler: Option<Box<dyn crate::ResumeHandler>>,
    ) -> Result<Self> {
        let effects = Rc::new(RefCell::new(vt::Effects::new(options)?));
        let (pty, outbound) = match backend {
            Backend::Owned(pty) => {
                let outbound = Outbound::Owned(pty.input.clone(), pty.exit.clone());
                (Some(pty), outbound)
            }
            Backend::Attached(host) => (
                None,
                Outbound::Attached {
                    host: RefCell::new(host),
                    exit: Default::default(),
                },
            ),
            Backend::Replay => (None, Outbound::Replay),
        };
        let outbound = Rc::new(outbound);
        if let (Some(handler), Some(pty)) = (handler, &pty) {
            effects.borrow_mut().resume = Some(vt::ResumeReports {
                handler,
                source: pty.resume_source(),
            });
        }
        vt::callbacks(&mut terminal, &effects, outbound.clone())?;
        let columns = terminal.cols().map_err(|e| e.to_string())?.into();
        let rows = terminal.rows().map_err(|e| e.to_string())?.into();
        let cwd = vt::optional_text(terminal.pwd().map_err(|e| e.to_string())?).or(cwd);
        let search = Search::new(&terminal).map_err(|e| e.to_string())?;
        let mut session = Self {
            id: SessionId(uuid::Uuid::new_v4()),
            views: Default::default(),
            outbound,
            terminal,
            pty,
            effects,
            search,
            renderer: vt::Renderer::new()?,
            encoder: Encoder::new().map_err(|e| e.to_string())?,
            key_event: Event::new().map_err(|e| e.to_string())?,
            keyboard_options: KeyboardOptions::default(),
            cursor_defaults: CursorDefaults::default(),
            mouse_encoder: mouse::Encoder::new().map_err(|e| e.to_string())?,
            mouse_event: mouse::Event::new().map_err(|e| e.to_string())?,
            mouse_buttons: 0,
            encoded: Vec::with_capacity(128),
            gesture: gesture::Gesture::new().map_err(|e| e.to_string())?,
            gesture_options: GestureOptions::default(),
            match_buffer: MatchBuffer::new(),
            clock: Instant::now(),
            animation_due: None,
            columns,
            rows,
            cell_width,
            cell_height,
            revision: 0,
            title: String::new(),
            cwd,
            output_revision: 0,
            #[cfg(feature = "gpu-experiment")]
            gpu_activity: 1,
            scrollback_rows: 0,
            viewport_offset: 0,
            alternate_screen: false,
            exit_code: None,
            pending: true,
            force_frame: true,
        };
        session.mouse_encoder.set_track_last_cell(true);
        session.refresh()?;
        Ok(session)
    }

    fn check_reply(&self) -> Result<()> {
        if let Some(pty) = &self.pty {
            pty.check_error()?;
        }
        self.effects.borrow().check_error()?;
        match self.effects.borrow_mut().reply_error.take() {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    fn changed(&mut self) {
        self.pending = true;
        // Kitty animation ticks change the frame revision, not input/output
        // activity. They must not keep postponing cursor blink deadlines.
        #[cfg(feature = "gpu-experiment")]
        {
            self.gpu_activity = self.gpu_activity.wrapping_add(1);
        }
    }

    fn refresh(&mut self) -> Result<bool> {
        self.check_reply()?;
        let now = self.clock.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
        if self.animation_due.is_some_and(|due| now >= due) {
            self.pending = true;
        }
        let exit = self.outbound.exit_code();
        let exit_changed = exit != self.exit_code;
        if !self.pending && !exit_changed {
            return Ok(false);
        }
        // Output can arrive after the exit notification. Apply the boundary again
        // after each drain, so late active claims cannot outlive their process.
        if let Some(code) = exit {
            let mut state = self.effects.borrow_mut();
            state.apply_intelligence(IntelligenceEvent::Exited(code));
        }
        if exit_changed {
            self.exit_code = exit;
            self.effects
                .borrow_mut()
                .push("exit", json!({"exit_code":exit}));
        }
        self.animation_due = self
            .terminal
            .kitty_graphics()
            .map_err(|e| e.to_string())?
            .tick_animation(now)
            .map_err(|e| e.to_string())?;
        let title = self.terminal.title().map_err(|e| e.to_string())?;
        if self.title.as_bytes() != title {
            self.title.clear();
            self.title.push_str(&String::from_utf8_lossy(title));
        }
        if let Some(cwd) = self.effects.borrow_mut().cwd_changed.take() {
            self.cwd = cwd;
        }
        let scrollbar = self.terminal.scrollbar().map_err(|e| e.to_string())?;
        self.scrollback_rows =
            u32::try_from(self.terminal.scrollback_rows().map_err(|e| e.to_string())?)
                .map_err(|_| "scrollback row count exceeds native coordinate range")?;
        self.viewport_offset = u32::try_from(
            scrollbar
                .total
                .saturating_sub(scrollbar.len)
                .saturating_sub(scrollbar.offset),
        )
        .map_err(|_| "viewport offset exceeds native coordinate range")?;
        let alternate =
            self.terminal.active_screen().map_err(|e| e.to_string())? == Screen::Alternate;
        let screen_changed = alternate != self.alternate_screen;
        self.alternate_screen = alternate;
        self.revision = self.revision.wrapping_add(1);
        self.renderer.update(
            &self.terminal,
            self.force_frame,
            screen_changed,
            self.revision,
            false,
        )?;
        self.renderer.frame.revision = self.revision;
        self.force_frame = false;
        self.pending = false;
        Ok(true)
    }

    /// Install a thread-safe host notification. Existing readiness is checked
    /// under the producer lock, so attaching after spawn cannot lose an edge.
    pub fn set_waker(&mut self, waker: Arc<dyn Fn() + Send + Sync>) {
        if let Some(pty) = &self.pty {
            pty.set_waker(waker.clone());
            if pty.exit.load(Ordering::Acquire) != -1 {
                waker();
            }
        }
    }

    /// Capture a finite turn. Bytes arriving later belong to the next turn.
    pub fn begin_tick(&self) -> usize {
        self.pty.as_ref().map_or(0, pty::Pty::begin_output)
    }

    pub fn pending_output_bytes(&self) -> usize {
        self.pty.as_ref().map_or(0, pty::Pty::output_bytes)
    }
    pub fn output_drained(&self) -> bool {
        match &self.pty {
            Some(pty) => pty.output_drained(),
            None => !self.is_alive(),
        }
    }

    /// Consume one reusable transport buffer, the scheduling preemption point.
    /// Native parsing of an already-started buffer is atomic.
    pub fn consume_output(&mut self) -> Result<usize> {
        self.check_reply()?;
        let Some((bytes, count)) = self.pty.as_ref().and_then(pty::Pty::take_output) else {
            return Ok(0);
        };
        let result = self.ingest(&bytes[..count]);
        self.pty.as_ref().unwrap().recycle_output(bytes);
        result?;
        Ok(count)
    }

    /// Finish deferred native state and service animation or exit deadlines.
    pub fn finish_tick(&mut self) -> Result<bool> {
        let changed = self.refresh()?;
        self.check_reply()?;
        Ok(changed)
    }

    pub fn next_deadline(&self) -> Option<Instant> {
        self.animation_due
            .and_then(|ms| self.clock.checked_add(Duration::from_millis(ms)))
    }

    pub fn tick(&mut self) -> Result<bool> {
        let mut remaining = self.begin_tick();
        while remaining != 0 {
            let count = self.consume_output()?;
            if count == 0 {
                break;
            }
            remaining = remaining.saturating_sub(count);
            if self
                .next_deadline()
                .is_some_and(|due| due <= Instant::now())
            {
                break;
            }
        }
        let changed = self.finish_tick()?;
        if self.pending_output_bytes() != 0 {
            if let Some(pty) = &self.pty {
                pty.wake();
            }
        }
        Ok(changed)
    }

    /// Current terminal revision, without allocating an inspection report.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Whether the owned or host-provided transport still accepts input.
    pub fn is_alive(&self) -> bool {
        self.mode() != SessionMode::Replay && self.outbound.exit_code().is_none()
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
            pid: self.pty.as_ref().map(|pty| pty.pid),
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
        let mut snapshot =
            crate::TerminalIntelligence::from(self.effects.borrow().intelligence.snapshot());
        snapshot.replay = self.mode() == SessionMode::Replay;
        snapshot
    }

    /// Current signals only. Restoring a VT snapshot never restores these reports.
    pub fn intelligence(&self) -> crate::TerminalIntelligence {
        let mut snapshot = self.activity_intelligence();
        if let Some(pty) = self.pty.as_ref().filter(|_| self.is_alive()) {
            snapshot.foreground = pty.foreground();
        }
        snapshot
    }

    pub fn send(&mut self, bytes: &[u8]) -> Result<()> {
        self.outbound.submit(bytes)?;
        if !bytes.is_empty() {
            self.clear_preedit();
        }
        self.terminal
            .scroll_viewport(ScrollViewport::Bottom)
            .map_err(|e| e.to_string())?;
        self.changed();
        self.refresh()?;
        Ok(())
    }

    fn ingest(&mut self, bytes: &[u8]) -> Result<()> {
        vt::write(&mut self.terminal, &self.effects, bytes)?;
        self.views.write(bytes);
        if self.mode() != SessionMode::Replay {
            self.output_revision = self.output_revision.saturating_add(1);
        }
        self.effects
            .borrow_mut()
            .push("output", json!({"bytes":bytes.len()}));
        self.changed();
        Ok(())
    }

    /// Feed a host stream or replay. The engine alone reads an owned PTY.
    pub fn feed(&mut self, bytes: &[u8]) -> Result<()> {
        if self.pty.is_some() {
            return Err("cannot feed an owned PTY".into());
        }
        if self.outbound.exit_code().is_some() {
            return Err("host already reported exit".into());
        }
        if bytes.is_empty() {
            return self.check_reply();
        }
        self.ingest(bytes)?;
        self.refresh()?;
        self.check_reply()
    }

    pub fn key(&mut self, name: &str) -> Result<()> {
        self.keyboard(input::agent_key(name)?)
    }

    /// Update host composition without writing to the terminal, PTY, or snapshot.
    /// An empty string cancels composition. Commit with keyboard, send, or paste.
    pub fn set_preedit(&mut self, text: &str) -> Result<()> {
        if text.chars().any(char::is_control) {
            return Err("preedit must not contain control characters".into());
        }
        if self.renderer.frame.preedit == text {
            return Ok(());
        }
        self.renderer.frame.preedit.clear();
        self.renderer.frame.preedit.push_str(text);
        self.changed();
        self.refresh()?;
        Ok(())
    }

    fn clear_preedit(&mut self) {
        if !self.renderer.frame.preedit.is_empty() {
            self.renderer.frame.preedit.clear();
            self.changed();
        }
    }

    pub fn keyboard_options(&self) -> KeyboardOptions {
        self.keyboard_options
    }

    pub fn set_keyboard_options(&mut self, options: KeyboardOptions) {
        self.keyboard_options = options;
    }

    pub fn gesture_options(&self) -> &GestureOptions {
        &self.gesture_options
    }

    /// Reset the active click sequence while preserving the visible selection.
    pub fn set_gesture_options(&mut self, options: GestureOptions) -> Result<()> {
        options.validate()?;
        if self.gesture_options != options {
            self.gesture.reset(&self.terminal);
            self.gesture_options = options;
        }
        Ok(())
    }

    pub fn cursor_defaults(&self) -> CursorDefaults {
        self.cursor_defaults
    }

    pub fn set_cursor_defaults(&mut self, defaults: CursorDefaults) -> Result<()> {
        inspection::apply_cursor_defaults(&mut self.terminal, defaults)?;
        self.cursor_defaults = defaults;
        self.views.set_cursor_defaults(defaults);
        self.changed();
        self.refresh()?;
        Ok(())
    }

    fn prepare_key(&mut self, input: KeyInput) -> Result<()> {
        if input.modifiers & !1023 != 0 || input.consumed_modifiers & !1023 != 0 {
            return Err("unknown keyboard modifier bits".into());
        }
        if !crate::is_valid_key_text(&input.text) {
            return Err("keyboard text must not contain C0 or DEL".into());
        }
        self.key_event
            .set_action(match input.action {
                KeyAction::Press => Action::Press,
                KeyAction::Repeat => Action::Repeat,
                KeyAction::Release => Action::Release,
            })
            .set_key(input.physical_key)
            .set_mods(input::modifiers(input.modifiers));
        self.key_event
            .set_consumed_mods(input::modifiers(input.consumed_modifiers));
        self.key_event
            .set_unshifted_codepoint(input.unshifted_codepoint.unwrap_or('\0'));
        self.key_event.set_composing(input.composing);
        self.key_event.set_utf8(if input.text.is_empty() {
            None
        } else {
            Some(input.text)
        });
        self.encoder.set_options_from_terminal(&self.terminal);
        self.encoder
            .set_macos_option_as_alt(match self.keyboard_options.macos_option_as_alt {
                MacosOptionAsAlt::False => libghostty_vt::key::OptionAsAlt::False,
                MacosOptionAsAlt::True => libghostty_vt::key::OptionAsAlt::True,
                MacosOptionAsAlt::Left => libghostty_vt::key::OptionAsAlt::Left,
                MacosOptionAsAlt::Right => libghostty_vt::key::OptionAsAlt::Right,
            });
        if let Some(mode) = self.keyboard_options.backarrow_key_mode {
            self.encoder.set_backarrow_key_mode(mode);
        }
        Ok(())
    }

    fn encode_key(&mut self, input: KeyInput) -> Result<()> {
        self.prepare_key(input)?;
        self.encoded.clear();
        self.encoder
            .encode_to_vec(&self.key_event, &mut self.encoded)
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn keyboard(&mut self, input: KeyInput) -> Result<()> {
        self.outbound.live()?;
        let committed_text = !input.composing && !input.text.is_empty();
        let cancel = input.physical_key == PhysicalKey::Escape;
        let pressed = !matches!(input.action, KeyAction::Release);
        self.encode_key(input)?;
        let has_output = !self.encoded.is_empty();
        // Legacy releases and modifier-only events can legitimately produce no bytes.
        if has_output {
            self.outbound.submit(&self.encoded)?;
        }
        self.finish_keyboard(
            pressed && (cancel || (committed_text && has_output)),
            has_output,
        )
    }

    /// Validate and encode a group before submitting it in order.
    /// Encoded backlog uses an unlinked file, not a second payload-sized buffer.
    pub fn keyboard_batch(&mut self, inputs: impl IntoIterator<Item = KeyInput>) -> Result<()> {
        self.outbound.live()?;
        let mut batch = pty::temporary_file().map_err(|error| error.to_string())?;
        let mut clear_preedit = false;
        for input in inputs {
            let committed_text = !input.composing && !input.text.is_empty();
            let cancel = input.physical_key == PhysicalKey::Escape;
            let pressed = !matches!(input.action, KeyAction::Release);
            self.encode_key(input)?;
            let has_output = !self.encoded.is_empty();
            batch
                .write_all(&self.encoded)
                .map_err(|error| error.to_string())?;
            clear_preedit |= pressed && (cancel || (committed_text && has_output));
        }
        let has_output = batch.stream_position().map_err(|error| error.to_string())? != 0;
        batch.rewind().map_err(|error| error.to_string())?;
        if has_output {
            self.outbound.submit_reader(&mut batch)?;
        }
        self.finish_keyboard(clear_preedit, has_output)
    }

    fn finish_keyboard(&mut self, clear_preedit: bool, has_output: bool) -> Result<()> {
        if clear_preedit {
            self.clear_preedit();
        }
        if !has_output {
            self.refresh()?;
            return Ok(());
        }
        self.terminal
            .scroll_viewport(ScrollViewport::Bottom)
            .map_err(|e| e.to_string())?;
        self.changed();
        self.refresh()?;
        Ok(())
    }

    /// Commit text without physical-key metadata or paste framing.
    /// C0 and DEL require explicit physical-key or raw input actions.
    pub fn commit_text(&mut self, text: &str) -> Result<()> {
        self.keyboard(KeyInput {
            action: KeyAction::Press,
            physical_key: PhysicalKey::Unidentified,
            modifiers: 0,
            consumed_modifiers: 0,
            unshifted_codepoint: None,
            text: text.into(),
            composing: false,
        })
    }

    pub fn paste(&mut self, bytes: &[u8]) -> Result<()> {
        self.outbound.live()?;
        self.check_reply()?;
        vt::paste(&mut self.terminal, &self.effects, |writer| {
            writer.write_all(bytes)
        })?;
        self.check_reply()?;
        self.clear_preedit();
        self.terminal
            .scroll_viewport(ScrollViewport::Bottom)
            .map_err(|e| e.to_string())?;
        self.changed();
        self.refresh()?;
        Ok(())
    }

    pub fn resize(
        &mut self,
        columns: u32,
        rows: u32,
        cell_width: u32,
        cell_height: u32,
    ) -> Result<()> {
        let size = PtySize::new(columns, rows, cell_width, cell_height)?;
        if (self.columns, self.rows, self.cell_width, self.cell_height)
            == (columns, rows, cell_width, cell_height)
        {
            return self.check_reply();
        }
        let live = self.is_alive();
        let resize_transport = |size: PtySize| -> io::Result<()> {
            if !live {
                return Ok(());
            }
            if let Some(pty) = &self.pty {
                pty.resize(size.columns, size.rows, size.width, size.height)
            } else if let Outbound::Attached { host, .. } = &*self.outbound {
                host.borrow_mut().resize(size)
            } else {
                Ok(())
            }
        };
        resize_transport(size).map_err(|e| e.to_string())?;
        if let Err(error) = self
            .terminal
            .resize(size.columns, size.rows, cell_width, cell_height)
        {
            let old = PtySize::new(self.columns, self.rows, self.cell_width, self.cell_height)?;
            if let Err(rollback) = resize_transport(old) {
                return Err(format!("{error}; restoring PTY size failed: {rollback}"));
            }
            return Err(error.to_string());
        }
        self.columns = columns;
        self.rows = rows;
        self.cell_width = cell_width;
        self.cell_height = cell_height;
        self.views.resize(columns, rows, cell_width, cell_height);
        self.force_frame = true;
        self.changed();
        self.refresh()?;
        self.check_reply()
    }

    pub fn scroll(&mut self, navigation: ScrollNavigation) -> Result<()> {
        let native = inspection::scroll_navigation(navigation)?;
        self.terminal
            .scroll_viewport(native)
            .map_err(|e| e.to_string())?;
        self.changed();
        self.refresh()?;
        Ok(())
    }

    pub fn theme(&self) -> Result<ThemeReport> {
        vt::theme_report(&self.terminal)
    }

    pub fn set_theme(&mut self, theme: &Theme) -> Result<()> {
        let previous = vt::color_scheme(&self.terminal);
        vt::apply_theme(&mut self.terminal, theme)?;
        self.views.set_theme(theme);
        self.force_frame = true;
        self.changed();
        self.refresh()?;
        let scheme = vt::color_scheme(&self.terminal);
        if self.is_alive()
            && previous != scheme
            && self
                .terminal
                .mode(Mode::COLOR_SCHEME_REPORT)
                .map_err(|e| e.to_string())?
        {
            if let Some(scheme) = scheme {
                let mut bytes = [0; 16];
                let size = scheme.encode(&mut bytes).map_err(|e| e.to_string())?;
                self.outbound.report(&bytes[..size])?;
            }
        }
        self.check_reply()
    }

    pub fn focus(&mut self, focused: bool) -> Result<()> {
        if focused {
            let mut state = self.effects.borrow_mut();
            state.apply_intelligence(IntelligenceEvent::Acknowledge);
        }
        if !focused {
            self.clear_preedit();
            self.refresh()?;
        }
        if !self.is_alive()
            || !self
                .terminal
                .mode(Mode::FOCUS_EVENT)
                .map_err(|e| e.to_string())?
        {
            return Ok(());
        }
        let event = if focused {
            libghostty_vt::focus::Event::Gained
        } else {
            libghostty_vt::focus::Event::Lost
        };
        let mut bytes = [0; 8];
        let size = event.encode(&mut bytes).map_err(|e| e.to_string())?;
        self.outbound.report(&bytes[..size])
    }

    /// Whether a running application requests pointer reports rather than host selection.
    pub fn mouse_tracking(&self) -> Result<bool> {
        if !self.is_alive() {
            return Ok(false);
        }
        for mode in [
            Mode::X10_MOUSE,
            Mode::NORMAL_MOUSE,
            Mode::BUTTON_MOUSE,
            Mode::ANY_MOUSE,
        ] {
            if self.terminal.mode(mode).map_err(|e| e.to_string())? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether a running application requests motion without a pressed button.
    /// Button-motion reporting remains tied to the controller's captured gesture.
    #[cfg(feature = "gpu-experiment")]
    pub fn mouse_motion_tracking(&self) -> Result<bool> {
        Ok(self.is_alive() && libghostty_vt::offscreen::mouse_motion_tracking(&self.terminal)?)
    }

    /// Whether wheel input should become cursor keys for a running alternate-screen application.
    pub fn alternate_scroll(&self) -> Result<bool> {
        Ok(self.is_alive()
            && self.terminal.active_screen().map_err(|e| e.to_string())? == Screen::Alternate
            && self
                .terminal
                .mode(Mode::ALT_SCROLL)
                .map_err(|e| e.to_string())?)
    }

    pub fn mouse(&mut self, request: MouseInput) -> Result<()> {
        self.outbound.live()?;
        let buttons = self.prepare_mouse(request, self.mouse_buttons)?;
        self.encode_mouse()?;
        if !self.encoded.is_empty() {
            self.outbound.submit(&self.encoded)?;
        }
        self.mouse_buttons = buttons;
        Ok(())
    }

    /// Validate and encode a group before submitting it in order.
    /// Commit the resulting button state only after successful submission.
    pub fn mouse_batch(&mut self, inputs: impl IntoIterator<Item = MouseInput>) -> Result<()> {
        self.outbound.live()?;
        let mut batch = pty::temporary_file().map_err(|error| error.to_string())?;
        let mut buttons = self.mouse_buttons;
        for input in inputs {
            buttons = self.prepare_mouse(input, buttons)?;
            self.encode_mouse()?;
            batch
                .write_all(&self.encoded)
                .map_err(|error| error.to_string())?;
        }
        batch.rewind().map_err(|error| error.to_string())?;
        self.outbound.submit_reader(&mut batch)?;
        self.mouse_buttons = buttons;
        Ok(())
    }

    fn prepare_mouse(&mut self, request: MouseInput, buttons: u8) -> Result<u8> {
        self.point(request.column, request.row)?;
        if !request.column_fraction.is_finite()
            || !request.row_fraction.is_finite()
            || !(0.0..1.0).contains(&request.column_fraction)
            || !(0.0..1.0).contains(&request.row_fraction)
        {
            return Err(
                "mouse fractions must be finite numbers from 0.0 inclusive to 1.0 exclusive".into(),
            );
        }
        if request.modifiers & !15 != 0 {
            return Err("unsupported mouse modifiers".into());
        }
        let action = match request.action.as_str() {
            "press" => mouse::Action::Press,
            "release" => mouse::Action::Release,
            "move" => mouse::Action::Motion,
            _ => return Err("mouse action must be press, release, or move".into()),
        };
        let (button, bit) = match request.button.as_str() {
            "left" => (Some(mouse::Button::Left), 1),
            "middle" => (Some(mouse::Button::Middle), 2),
            "right" => (Some(mouse::Button::Right), 4),
            "wheel_up" => (Some(mouse::Button::Four), 0),
            "wheel_down" => (Some(mouse::Button::Five), 0),
            "wheel_left" => (Some(mouse::Button::Six), 0),
            "wheel_right" => (Some(mouse::Button::Seven), 0),
            "button_8" => (Some(mouse::Button::Eight), 8),
            "button_9" => (Some(mouse::Button::Nine), 16),
            "none" => (None, 0),
            _ => return Err("unknown mouse button".into()),
        };
        self.mouse_event
            .set_action(action)
            .set_button(button)
            .set_mods(input::modifiers(request.modifiers))
            .set_position(mouse::Position {
                x: ((f64::from(request.column) + request.column_fraction)
                    * f64::from(self.cell_width)) as f32,
                y: ((f64::from(request.row) + request.row_fraction) * f64::from(self.cell_height))
                    as f32,
            });
        self.mouse_encoder.set_options_from_terminal(&self.terminal);
        self.mouse_encoder.set_any_button_pressed(buttons != 0);
        self.mouse_encoder
            .set_size(mouse::EncoderSize {
                screen_width: self.columns * self.cell_width,
                screen_height: self.rows * self.cell_height,
                cell_width: self.cell_width,
                cell_height: self.cell_height,
                ..Default::default()
            })
            .map_err(|e| e.to_string())?;
        Ok(match action {
            mouse::Action::Press => buttons | bit,
            mouse::Action::Release => buttons & !bit,
            _ => buttons,
        })
    }

    fn encode_mouse(&mut self) -> Result<()> {
        self.encoded.clear();
        self.mouse_encoder
            .encode_to_vec(&self.mouse_event, &mut self.encoded)
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    fn point(&self, column: u32, row: u32) -> Result<Point> {
        inspection::point(self.columns, self.rows, column, row)
    }

    pub fn select(&mut self, request: SelectionInput) -> Result<String> {
        inspection::select(&self.terminal, self.columns, self.rows, request)?;
        self.force_frame = true;
        self.changed();
        self.refresh()?;
        self.selection_text()
    }

    pub fn gesture(&mut self, request: GestureInput) -> Result<String> {
        if request.modifiers & !4 != 0 {
            return Err("native selection gestures support only the Alt rectangle modifier".into());
        }
        let column = request.column.clamp(0, self.columns as i32 - 1) as u32;
        let row = request.row.clamp(0, self.rows as i32 - 1) as u32;
        let point = Coordinate {
            x: column as u16,
            y: row,
        };
        if !request.column_fraction.is_finite()
            || !request.row_fraction.is_finite()
            || !(0.0..=1.0).contains(&request.column_fraction)
            || !(0.0..=1.0).contains(&request.row_fraction)
        {
            return Err("gesture fractions must be finite numbers from 0.0 through 1.0".into());
        }
        // Native drag thresholds depend on the precise position within each cell.
        // Cell-center defaults retain native policy; supplied fractions retain pointer precision.
        let position = (
            (f64::from(request.column) + request.column_fraction) * f64::from(self.cell_width),
            (f64::from(request.row) + request.row_fraction) * f64::from(self.cell_height),
        );
        let geometry = gesture::Geometry {
            columns: self.columns,
            cell_width: self.cell_width,
            padding_left: 0,
            screen_height: self.rows * self.cell_height,
        };
        let selection = match request.action.as_str() {
            "press" => {
                if !(1..=3).contains(&request.click_count) {
                    return Err("click_count must be 1..3".into());
                }
                let mut event = gesture::PressEvent::new().map_err(|e| e.to_string())?;
                event
                    .set_position(position.0, position.1)
                    .map_err(|e| e.to_string())?
                    .set_time(self.clock.elapsed())
                    .map_err(|e| e.to_string())?
                    .set_repeat_interval(Duration::from_millis(
                        self.gesture_options.multi_click_interval_ms,
                    ))
                    .map_err(|e| e.to_string())?
                    .set_repeat_distance(
                        self.gesture_options
                            .multi_click_distance_px
                            .unwrap_or(f64::from(self.cell_width)),
                    )
                    .map_err(|e| e.to_string())?;
                if let Some(codepoints) = &self.gesture_options.word_boundary_codepoints {
                    event
                        .set_word_boundary_codepoints(codepoints)
                        .map_err(|e| e.to_string())?;
                }
                // Explicit multi-click hints choose native behavior, not a text scanner.
                let options = &self.gesture_options;
                let behaviors = if request.click_count > 1 {
                    let behavior = if request.click_count == 2 {
                        options.double_click
                    } else {
                        options.triple_click
                    };
                    gesture::Behaviors::new()
                        .with_single_click_behavior(behavior.into())
                        .with_double_click_behavior(behavior.into())
                        .with_triple_click_behavior(behavior.into())
                } else {
                    gesture::Behaviors::new()
                        .with_single_click_behavior(options.single_click.into())
                        .with_double_click_behavior(options.double_click.into())
                        .with_triple_click_behavior(options.triple_click.into())
                };
                event.set_behaviors(&behaviors).map_err(|e| e.to_string())?;
                let grid = self
                    .terminal
                    .grid_ref(Point::Viewport(point))
                    .map_err(|e| e.to_string())?;
                event
                    .apply(&mut self.gesture, &self.terminal, grid)
                    .map_err(|e| e.to_string())?
            }
            "drag" => {
                let mut event = gesture::DragEvent::new().map_err(|e| e.to_string())?;
                event
                    .set_position(position.0, position.1)
                    .map_err(|e| e.to_string())?
                    .set_rectangle(request.modifiers & 4 != 0)
                    .map_err(|e| e.to_string())?;
                if let Some(codepoints) = &self.gesture_options.word_boundary_codepoints {
                    event
                        .set_word_boundary_codepoints(codepoints)
                        .map_err(|e| e.to_string())?;
                }
                let grid = self
                    .terminal
                    .grid_ref(Point::Viewport(point))
                    .map_err(|e| e.to_string())?;
                event
                    .apply(&mut self.gesture, &self.terminal, grid, geometry)
                    .map_err(|e| e.to_string())?
            }
            "release" => {
                let grid = self
                    .terminal
                    .grid_ref(Point::Viewport(point))
                    .map_err(|e| e.to_string())?;
                gesture::ReleaseEvent::new()
                    .map_err(|e| e.to_string())?
                    .apply(&mut self.gesture, &self.terminal, Some(grid))
                    .map_err(|e| e.to_string())?;
                return self.selection_text();
            }
            "autoscroll" => {
                let delta = match self
                    .gesture
                    .autoscroll(&self.terminal)
                    .map_err(|e| e.to_string())?
                {
                    gesture::Autoscroll::Up => -1,
                    gesture::Autoscroll::Down => 1,
                    _ => 0,
                };
                if delta != 0 {
                    self.terminal
                        .scroll_viewport(ScrollViewport::Delta(delta))
                        .map_err(|e| e.to_string())?;
                }
                let mut event = gesture::AutoscrollTickEvent::new().map_err(|e| e.to_string())?;
                event
                    .set_position(position.0, position.1)
                    .map_err(|e| e.to_string())?
                    .set_rectangle(request.modifiers & 4 != 0)
                    .map_err(|e| e.to_string())?;
                if let Some(codepoints) = &self.gesture_options.word_boundary_codepoints {
                    event
                        .set_word_boundary_codepoints(codepoints)
                        .map_err(|e| e.to_string())?;
                }
                event
                    .apply(&mut self.gesture, &self.terminal, point, geometry)
                    .map_err(|e| e.to_string())?
            }
            "reset" => {
                self.gesture.reset(&self.terminal);
                return self.clear_selection().map(|()| String::new());
            }
            _ => {
                return Err(
                    "gesture action must be press, drag, release, autoscroll, or reset".into(),
                );
            }
        };
        self.terminal
            .set_selection(selection)
            .map_err(|e| e.to_string())?;
        self.force_frame = true;
        self.changed();
        self.refresh()?;
        self.selection_text()
    }

    pub fn clear_selection(&mut self) -> Result<()> {
        inspection::clear_selection(&self.terminal)?;
        self.force_frame = true;
        self.changed();
        self.refresh()?;
        Ok(())
    }

    pub fn selection_text(&mut self) -> Result<String> {
        inspection::selection_text(&self.terminal)
    }

    pub fn search(&mut self, query: &str, direction: Option<&str>) -> Result<SearchResult> {
        let result = inspection::search(
            &mut self.terminal,
            &mut self.search,
            &mut self.match_buffer,
            self.rows,
            query,
            direction,
        )?;
        self.changed();
        self.refresh()?;
        Ok(result)
    }

    pub fn hyperlink(&self, column: u32, row: u32) -> Result<Option<String>> {
        let grid = self
            .terminal
            .grid_ref(self.point(column, row)?)
            .map_err(|e| e.to_string())?;
        let size = match grid.hyperlink_uri(&mut []) {
            Ok(0) => return Ok(None),
            Ok(size) => size,
            Err(libghostty_vt::Error::OutOfSpace { required }) => required,
            Err(error) => return Err(error.to_string()),
        };
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(size)
            .map_err(|error| error.to_string())?;
        bytes.resize(size, 0);
        let size = grid.hyperlink_uri(&mut bytes).map_err(|e| e.to_string())?;
        bytes.truncate(size);
        String::from_utf8(bytes)
            .map(Some)
            .map_err(|e| e.to_string())
    }

    pub fn read(&self, scope: &str, format: &str) -> Result<String> {
        inspection::read(
            &self.terminal,
            self.columns,
            self.rows,
            scope,
            inspection::parse_format(format)?,
            || Ok(self.scrollback_rows as usize),
        )
    }

    pub fn frame(&mut self) -> Result<&Frame> {
        self.frame_with_options(FrameOptions::default())
    }

    pub fn frame_with_options(&mut self, options: FrameOptions) -> Result<&Frame> {
        self.refresh()?;
        self.renderer.set_overscan(options)?;
        self.renderer
            .update(&self.terminal, false, false, self.revision, true)?;
        Ok(&self.renderer.frame)
    }

    pub fn events(&self, after: u64) -> Result<EventBatch> {
        self.effects.borrow_mut().events(after)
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

    /// Effective Kitty image budget in bytes for the active screen.
    /// Both screens receive the same budget during creation and restore.
    pub fn image_storage_limit(&self) -> Result<u64> {
        self.terminal
            .kitty_image_storage_limit()
            .map_err(|e| e.to_string())
    }

    pub fn with_image<R>(
        &self,
        id: u32,
        visitor: impl FnOnce(ImageResource<'_>) -> R,
    ) -> Result<R> {
        images::with_resource(&self.terminal, id, visitor)
    }

    /// Explicit closure discards the host's resume record before PTY termination.
    pub fn close_resume(&mut self) {
        if let Some(mut resume) = self.effects.borrow_mut().resume.take() {
            resume.handler.close();
        }
    }

    pub fn snapshot(&mut self) -> Result<Vec<u8>> {
        let mut writer = CheckedWriter::default();
        self.terminal
            .encode_snapshot(&mut writer)
            .map_err(|e| e.to_string())?;
        Ok(writer.bytes)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // Host shutdown disarms the handler before owned child termination.
        // Only explicit closure invokes close(); handler Drop belongs to the host.
        self.effects.borrow_mut().resume.take();
        self.gesture.reset(&self.terminal);
    }
}

fn dimensions(columns: u32, rows: u32) -> Result<(u16, u16)> {
    let columns = u16::try_from(columns)
        .ok()
        .filter(|value| *value != 0)
        .ok_or("columns must be from 1 through 65535")?;
    let rows = u16::try_from(rows)
        .ok()
        .filter(|value| *value != 0)
        .ok_or("rows must be from 1 through 65535")?;
    Ok((columns, rows))
}

/// Validate native grid coordinates and the PTY's positive u16 pixel dimensions.
pub fn validate_size(columns: u32, rows: u32, cell_width: u32, cell_height: u32) -> Result<()> {
    dimensions(columns, rows)?;
    for (cells, metric) in [(columns, cell_width), (rows, cell_height)] {
        if metric == 0
            || cells
                .checked_mul(metric)
                .is_none_or(|pixels| pixels > u32::from(u16::MAX))
        {
            return Err(
                "cell metrics must be positive and total pixel dimensions at most 65535".into(),
            );
        }
    }
    Ok(())
}

fn format_selection<'t>(
    terminal: &'t Terminal<'_, '_>,
    selection: Option<Selection<'t>>,
    format: Format,
) -> Result<String> {
    let mut formatter = Formatter::new(terminal).map_err(|e| e.to_string())?;
    formatter
        .set_format(format)
        .and_then(|f| f.set_trim(true))
        .and_then(|f| f.set_unwrap(true))
        .and_then(|f| f.set_selection(selection))
        .map_err(|e| e.to_string())?;
    let mut writer = CheckedWriter::default();
    // The writer only appends bytes. It never calls into this formatter or terminal.
    unsafe { formatter.format_write(&mut writer) }.map_err(|e| e.to_string())?;
    String::from_utf8(writer.bytes).map_err(|e| e.to_string())
}

fn selection_match(
    terminal: &Terminal<'_, '_>,
    selection: Selection<'_>,
    rows: u32,
    index: Option<usize>,
) -> Result<Option<SearchMatch>> {
    let start = terminal
        .point_from_grid_ref(selection.start(), Space::Viewport)
        .map_err(|e| e.to_string())?;
    let end = terminal
        .point_from_grid_ref(selection.end(), Space::Viewport)
        .map_err(|e| e.to_string())?;
    match (start, end) {
        (Some(start), Some(end)) if start.y < rows && end.y < rows => Ok(Some(SearchMatch {
            start: CellPosition {
                column: start.x.into(),
                row: start.y,
            },
            end: CellPosition {
                column: end.x.into(),
                row: end.y,
            },
            index,
        })),
        _ => Ok(None),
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
#[path = "tests.rs"]
mod tests;
