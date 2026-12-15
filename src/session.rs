#[cfg(feature = "recording")]
mod capture;
pub(crate) mod commands;
mod input;
mod inspection;
mod launch;
mod render;
pub(crate) mod resources;
pub(crate) mod view;
use crate::Event as IntelligenceEvent;
#[cfg(feature = "pty")]
use crate::pty;
use crate::{HostTransport, PtySize, SessionId, SessionMode, transport::Outbound};
use crate::{
    Result,
    model::{
        CellPosition, CursorDefaults, EventBatch, GestureOptions, KeyboardOptions,
        ScrollNavigation, SearchMatch, SearchResult, SelectionInput, SessionInfo, SessionOptions,
    },
    vt,
};
use launch::Backend;
use libghostty_vt::{
    Terminal,
    fmt::{Format, Formatter},
    key::{Encoder, Event},
    mouse,
    point::{Point, Space},
    screen::Screen,
    search::{MatchBuffer, Search},
    selection::{Selection, gesture},
    snapshot::Decoder,
};
use serde_json::json;
#[cfg(feature = "pty")]
use std::sync::{Arc, atomic::Ordering};
use std::{
    cell::RefCell,
    io::{self, Write},
    rc::Rc,
    time::{Duration, Instant},
};

pub(crate) fn temporary_file() -> io::Result<std::fs::File> {
    use std::os::unix::fs::MetadataExt;
    let file = tempfile::tempfile()?;
    if file.metadata()?.nlink() != 0 {
        return Err(io::Error::other("terminal spool file is not anonymous"));
    }
    Ok(file)
}

/// A session owns its VT and optional PTY on one engine thread.
/// Replayed VT state never impersonates a running process.
pub struct Session {
    id: SessionId,
    resources: resources::ResourceCounters,
    views: view::ViewFeed,
    outbound: Rc<Outbound>,
    terminal: Terminal<'static, 'static>,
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
    #[cfg(feature = "automation")]
    last_output: Option<Instant>,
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
    pub fn id(&self) -> SessionId {
        self.id
    }

    pub fn mode(&self) -> SessionMode {
        match &*self.outbound {
            #[cfg(feature = "pty")]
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
        #[cfg(feature = "png")]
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
            #[cfg(feature = "pty")]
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
        #[cfg(feature = "pty")] handler: Option<Box<dyn crate::ResumeHandler>>,
    ) -> Result<Self> {
        let effects = Rc::new(RefCell::new(vt::Effects::new(options)?));
        #[cfg(feature = "pty")]
        let mut pty = None;
        let outbound = match backend {
            #[cfg(feature = "pty")]
            Backend::Owned(child) => {
                let transport = Outbound::Owned(child.input.clone(), child.exit.clone());
                pty = Some(child);
                transport
            }
            Backend::Attached(host) => Outbound::Attached {
                host: RefCell::new(host),
                exit: Default::default(),
            },
            Backend::Replay => Outbound::Replay,
        };
        let outbound = Rc::new(outbound);
        #[cfg(feature = "pty")]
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
            resources: Default::default(),
            views: Default::default(),
            outbound,
            terminal,
            #[cfg(feature = "pty")]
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
            #[cfg(feature = "automation")]
            last_output: None,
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
        #[cfg(feature = "pty")]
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
            #[cfg(feature = "recording")]
            if let Some(code) = exit
                && let Some(recorder) = &mut self.effects.borrow_mut().recording
            {
                recorder.exited(code);
            }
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

    #[cfg(feature = "pty")]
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

    #[cfg(feature = "pty")]
    /// Capture a finite turn. Bytes arriving later belong to the next turn.
    pub fn begin_tick(&self) -> usize {
        self.pty.as_ref().map_or(0, pty::Pty::begin_output)
    }

    pub fn pending_output_bytes(&self) -> usize {
        #[cfg(feature = "pty")]
        if let Some(pty) = &self.pty {
            return pty.output_bytes();
        }
        0
    }
    pub fn output_drained(&self) -> bool {
        #[cfg(feature = "pty")]
        if let Some(pty) = &self.pty {
            return pty.output_drained();
        }
        !self.is_alive()
    }

    #[cfg(feature = "pty")]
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
        #[cfg(feature = "pty")]
        {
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
        }
        let changed = self.finish_tick()?;
        #[cfg(feature = "pty")]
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

    /// True when native shell integration places the cursor at a prompt or its input.
    pub fn at_prompt(&self) -> Result<bool> {
        self.terminal
            .is_cursor_at_prompt()
            .map_err(|e| e.to_string())
    }

    fn ingest(&mut self, bytes: &[u8]) -> Result<()> {
        let started = Instant::now();
        vt::write(&mut self.terminal, &self.effects, bytes)?;
        self.resources.record_ingest(bytes.len(), started.elapsed());
        #[cfg(feature = "recording")]
        self.record_change(|recorder| recorder.output(bytes));
        #[cfg(feature = "automation")]
        {
            self.last_output = Some(Instant::now());
        }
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
        #[cfg(feature = "pty")]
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

    pub fn scroll(&mut self, navigation: ScrollNavigation) -> Result<()> {
        let native = inspection::scroll_navigation(navigation)?;
        self.terminal
            .scroll_viewport(native)
            .map_err(|e| e.to_string())?;
        self.changed();
        self.refresh()?;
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

    #[cfg(feature = "pty")]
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
        #[cfg(feature = "pty")]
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
mod tests;
