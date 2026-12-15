use crate::{Event as IntelligenceEvent, Intelligence, IntelligenceSource};
use crate::{
    Result, images, intelligence,
    model::{
        ClipboardProvider, Cursor, EventBatch, Frame, FrameCell, FrameOptions, FrameRow,
        SessionEvent, SessionOptions, Theme, ThemeReport,
    },
    pty,
};
use libghostty_vt::{
    Terminal,
    color::{Palette, Rgb},
    effect::{
        ClipboardLocation, ClipboardMime, ClipboardReadError, ClipboardReplyContent,
        ClipboardWriteError, ProgressState, SemanticPromptKind, UnknownSequence,
    },
    render::{CellIterator, Dirty, Overscan, RenderState, RowIterator},
    screen::CellWide,
    style::{StyleColor, Underline},
    terminal::CursorStyle,
};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    collections::VecDeque,
    fs::File,
    io::{BufReader, BufWriter, Seek, SeekFrom, Write},
    rc::Rc,
    sync::LazyLock,
};

static CONTINUATION_BASELINE: LazyLock<Result<usize>> = LazyLock::new(|| {
    libghostty_vt::snapshot::Decoder::new_buf(&[])
        .map_err(|error| error.to_string())?
        .max_continuation_bytes()
        .map_err(|error| error.to_string())
});

pub fn png_setup() -> Result<()> {
    libghostty_vt::sys::ensure_png_decoder().map_err(|e| format!("initializing PNG decoder: {e}"))
}

// Callbacks run synchronously on the session thread. No VT mutation occurs in callbacks.
pub struct Effects {
    // Ghostty dispatches ST at ESC. Extension reports require the following '\\'.
    pending_extension: Vec<u8>,
    events: VecDeque<SessionEvent>,
    event_file: Option<BufWriter<File>>,
    retention: Option<usize>,
    sequence: u64,
    storage_error: Option<String>,
    // Current-state invalidations coalesce. They never write to the mandatory event file.
    latest_change: Option<(u64, IntelligenceSource)>,
    event_read_sequence: u64,
    event_read_offset: u64,
    pub clipboard_read: bool,
    pub clipboard_write: bool,
    pub clipboard_provider: Option<Box<dyn ClipboardProvider>>,
    pub cwd_changed: Option<Option<String>>,
    pub reply_error: Option<String>,
    pub explicit_paste: bool,
    pub intelligence: Intelligence,
    pub resume: Option<ResumeReports>,
}

pub(crate) struct ResumeReports {
    pub handler: Box<dyn crate::ResumeHandler>,
    pub source: pty::ResumeSource,
}

impl Effects {
    pub fn new(options: &SessionOptions) -> Result<Self> {
        Ok(Self {
            pending_extension: Vec::new(),
            events: VecDeque::new(),
            event_file: if options.event_retention.is_none() {
                Some(BufWriter::new(
                    pty::temporary_file().map_err(|error| error.to_string())?,
                ))
            } else {
                None
            },
            retention: options.event_retention,
            sequence: 0,
            storage_error: None,
            latest_change: None,
            event_read_sequence: 0,
            event_read_offset: 0,
            clipboard_read: options.clipboard_read,
            clipboard_write: options.clipboard_write,
            clipboard_provider: None,
            cwd_changed: None,
            reply_error: None,
            explicit_paste: false,
            intelligence: Intelligence::default(),
            resume: None,
        })
    }

    fn extension(&mut self, content: &[u8]) {
        if let Some(body) = content.strip_prefix(b"3008;") {
            self.apply_intelligence(IntelligenceEvent::Context(body));
        } else if let Some(body) = content.strip_prefix(b"26;") {
            self.apply_intelligence(IntelligenceEvent::Agent(body));
        } else if let Some(resume) = &mut self.resume {
            if let Some(body) = content.strip_prefix(b"7577;") {
                resume.source.report(resume.handler.as_mut(), 7577, body);
            } else if let Some(body) = content.strip_prefix(b"88;") {
                resume.source.report(resume.handler.as_mut(), 88, body);
            }
        }
    }

    pub fn apply_intelligence(&mut self, event: IntelligenceEvent<'_>) {
        let source = event.source();
        if !self.intelligence.apply(event) {
            return;
        }
        if let Some(sequence) = self.sequence.checked_add(1) {
            self.sequence = sequence;
            self.latest_change = Some((sequence, source));
        }
    }

    pub fn push(&mut self, kind: &'static str, data: Value) {
        if self.storage_error.is_some() {
            return;
        }
        let Some(sequence) = self.sequence.checked_add(1) else {
            self.storage_error = Some("event sequence overflow".into());
            return;
        };
        let event = SessionEvent {
            sequence,
            kind: kind.into(),
            data,
        };
        if let Some(file) = self.event_file.as_mut() {
            let result = (|| {
                file.seek(SeekFrom::End(0))
                    .map_err(|error| error.to_string())?;
                serde_json::to_writer(&mut *file, &event).map_err(|error| error.to_string())?;
                file.write_all(b"\n")
                    .and_then(|_| file.flush())
                    .map_err(|error| error.to_string())
            })();
            if let Err(error) = result {
                self.storage_error = Some(error);
                return;
            }
        } else if let Some(limit) = self.retention {
            if limit != 0 {
                if self.events.len() == limit {
                    self.events.pop_front();
                }
                if let Err(error) = self.events.try_reserve(1) {
                    self.storage_error = Some(error.to_string());
                    return;
                }
                self.events.push_back(event);
            }
        }
        self.sequence = sequence;
    }

    pub fn events(&mut self, after: u64) -> Result<EventBatch> {
        if let Some(error) = &self.storage_error {
            return Err(error.clone());
        }
        let mut events = Vec::new();
        let oldest = if let Some(file) = self.event_file.as_mut() {
            let start = if after >= self.event_read_sequence {
                self.event_read_offset
            } else {
                0
            };
            file.seek(SeekFrom::Start(start))
                .map_err(|error| error.to_string())?;
            let mut reader = BufReader::new(file.get_mut());
            for event in
                serde_json::Deserializer::from_reader(&mut reader).into_iter::<SessionEvent>()
            {
                let event = event.map_err(|error| error.to_string())?;
                if event.sequence > after {
                    events.try_reserve(1).map_err(|error| error.to_string())?;
                    events.push(event);
                }
            }
            self.event_read_offset = reader
                .stream_position()
                .map_err(|error| error.to_string())?;
            self.event_read_sequence = self.sequence;
            1
        } else {
            let limit = self.retention.expect("memory-backed event retention");
            let oldest = self.sequence.saturating_sub(limit as u64).saturating_add(1);
            events
                .try_reserve(self.events.len())
                .map_err(|error| error.to_string())?;
            events.extend(
                self.events
                    .iter()
                    .filter(|event| event.sequence > after && event.sequence >= oldest)
                    .cloned(),
            );
            oldest
        };
        if let Some((sequence, source)) = self
            .latest_change
            .filter(|(seq, _)| *seq > after && *seq >= oldest)
        {
            let index = events.partition_point(|event| event.sequence < sequence);
            events.try_reserve(1).map_err(|error| error.to_string())?;
            events.insert(
                index,
                SessionEvent {
                    sequence,
                    kind: "intelligence_changed".into(),
                    data: json!({"revision":self.intelligence.revision(), "source":source}),
                },
            );
        }
        Ok(EventBatch {
            events,
            next_sequence: self.sequence,
            oldest_sequence: oldest,
            gap: after.saturating_add(1) < oldest,
        })
    }

    pub fn check_error(&self) -> Result<()> {
        match &self.storage_error {
            Some(error) => Err(error.clone()),
            None => Ok(()),
        }
    }
}

pub fn configure(
    terminal: &mut Terminal<'static, 'static>,
    options: &SessionOptions,
) -> Result<()> {
    // None in our policy means unlimited, not the native byte-budget default.
    terminal
        .set_scrollback_max_bytes(Some(options.scrollback_max_bytes.unwrap_or(usize::MAX)))
        .map_err(|e| e.to_string())?;
    terminal
        .set_scrollback_max_lines(options.scrollback_max_lines)
        .map_err(|e| e.to_string())?;
    terminal
        .set_continuation_max_bytes(CONTINUATION_BASELINE.clone()?)
        .map_err(|e| e.to_string())?;
    // Some(u64::MAX) selects native address-space capacity; None resets to 10 MB.
    terminal
        .set_kitty_image_storage_limit(Some(options.image_storage_limit))
        .map_err(|e| e.to_string())?;
    terminal
        .set_kitty_image_from_file_allowed(options.image_file_access)
        .map_err(|e| e.to_string())?;
    let temp_dir = std::env::temp_dir();
    terminal
        .set_kitty_image_temp_file_dir(options.image_temp_file_access.then_some(temp_dir.as_path()))
        .map_err(|e| e.to_string())?;
    terminal
        .set_kitty_image_from_shared_mem_allowed(options.image_shared_memory_access)
        .map_err(|e| e.to_string())?;
    terminal
        .set_title_report_enabled(true)
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn unpack_rgb(color: u32) -> Rgb {
    Rgb {
        r: (color >> 16) as u8,
        g: (color >> 8) as u8,
        b: color as u8,
    }
}

pub fn apply_theme(terminal: &mut Terminal<'_, '_>, theme: &Theme) -> Result<()> {
    if theme.palette.len() != 256
        || theme
            .palette
            .iter()
            .copied()
            .chain(theme.foreground)
            .chain(theme.background)
            .chain(theme.cursor)
            .any(|color| color > 0xffffff)
    {
        return Err(
            "theme requires exactly 256 palette entries and RGB colors from 0 through 16777215"
                .into(),
        );
    }
    let palette = Palette(std::array::from_fn(|index| {
        unpack_rgb(theme.palette[index])
    }));
    terminal
        .set_default_fg_color(theme.foreground.map(unpack_rgb))
        .map_err(|e| e.to_string())?;
    terminal
        .set_default_bg_color(theme.background.map(unpack_rgb))
        .map_err(|e| e.to_string())?;
    terminal
        .set_default_cursor_color(theme.cursor.map(unpack_rgb))
        .map_err(|e| e.to_string())?;
    terminal
        .set_default_color_palette(Some(palette))
        .map_err(|e| e.to_string())?;
    Ok(())
}

pub fn color_scheme(terminal: &Terminal<'_, '_>) -> Option<libghostty_vt::report::ColorScheme> {
    use libghostty_vt::report::ColorScheme;
    terminal
        .default_bg_color()
        .ok()
        .flatten()
        .map(|background| {
            if background.perceived_luminance() > 0.5 {
                ColorScheme::Light
            } else {
                ColorScheme::Dark
            }
        })
}

pub fn theme_report(terminal: &Terminal<'_, '_>) -> Result<ThemeReport> {
    let defaults = Theme {
        foreground: terminal
            .default_fg_color()
            .map_err(|e| e.to_string())?
            .map(rgb),
        background: terminal
            .default_bg_color()
            .map_err(|e| e.to_string())?
            .map(rgb),
        cursor: terminal
            .default_cursor_color()
            .map_err(|e| e.to_string())?
            .map(rgb),
        palette: terminal
            .default_color_palette()
            .map_err(|e| e.to_string())?
            .0
            .into_iter()
            .map(rgb)
            .collect(),
    };
    let effective = Theme {
        foreground: terminal.fg_color().map_err(|e| e.to_string())?.map(rgb),
        background: terminal.bg_color().map_err(|e| e.to_string())?.map(rgb),
        cursor: terminal.cursor_color().map_err(|e| e.to_string())?.map(rgb),
        palette: terminal
            .color_palette()
            .map_err(|e| e.to_string())?
            .0
            .into_iter()
            .map(rgb)
            .collect(),
    };
    let color_scheme = color_scheme(terminal).map(|scheme| match scheme {
        libghostty_vt::report::ColorScheme::Light => "light",
        libghostty_vt::report::ColorScheme::Dark => "dark",
    });
    Ok(ThemeReport {
        defaults,
        effective,
        color_scheme,
    })
}

/// Scope explicit paste output separately from automatic native replies.
/// Native paste invokes the reader and all output callbacks synchronously.
pub fn paste(
    terminal: &mut Terminal<'static, 'static>,
    effects: &Rc<RefCell<Effects>>,
    reader: impl FnOnce(&mut dyn Write) -> std::io::Result<()>,
) -> Result<()> {
    effects.borrow_mut().explicit_paste = true;
    let result = terminal
        .paste(
            libghostty_vt::paste::Options::new()
                .with_source(libghostty_vt::paste::Source::Text)
                .with_allow_unsafe(true),
            &[ClipboardMime::new(b"text/plain;charset=utf-8")],
            |_, writer| reader(writer),
        )
        .map_err(|error| error.to_string());
    effects.borrow_mut().explicit_paste = false;
    result?;
    match effects.borrow_mut().reply_error.take() {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

/// Ghostty owns framing and cancellation. Stop at the exact native boundary
/// so a split ST cannot publish a report early or reorder it past another OSC.
pub fn write(
    terminal: &mut Terminal<'_, '_>,
    effects: &RefCell<Effects>,
    mut bytes: &[u8],
) -> Result<()> {
    use libghostty_vt::terminal::Boundary;
    while let Some(first) = bytes.first() {
        {
            let mut state = effects.borrow_mut();
            if !state.pending_extension.is_empty() {
                let mut pending = std::mem::take(&mut state.pending_extension);
                if *first == b'\\' {
                    state.extension(&pending);
                }
                pending.clear();
                state.pending_extension = pending;
            }
        }
        let Some(stop) = terminal
            .vt_write_until(bytes, Boundary::OSC_END)
            .map_err(|error| error.to_string())?
        else {
            break;
        };
        bytes = &bytes[stop.consumed..];
    }
    Ok(())
}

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
        .on_semantic_prompt(move |_, event| {
            let kind = match event.kind() {
                Ok(SemanticPromptKind::PromptStart) => "prompt_start",
                Ok(SemanticPromptKind::InputStart) => "input_start",
                Ok(SemanticPromptKind::OutputStart) => "output_start",
                Ok(SemanticPromptKind::CommandEnd) => "command_end",
                _ => return,
            };
            let mut state = commands.borrow_mut();
            if let Some(event) = intelligence::shell(event) {
                state.apply_intelligence(event);
            }
            state.push(
                kind,
                json!({
                    "command":optional_text(event.command()),
                    "exit_code":event.exit_code(),
                    "error":optional_text(event.error()),
                }),
            );
        })
        .map_err(|e| e.to_string())?;
    let programs = effects.clone();
    terminal
        .on_program_status(move |_, report| {
            if let Some(event) = intelligence::program(report) {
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
            if terminator == libghostty_vt::osc::Terminator::Bel {
                state.extension(content);
            } else if content.starts_with(b"3008;")
                || content.starts_with(b"26;")
                || (state.resume.is_some()
                    && (content.starts_with(b"7577;") || content.starts_with(b"88;")))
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
            if let Some(event) = intelligence::progress(report) {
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

fn mouse_shape(shape: libghostty_vt::mouse::Shape) -> Result<&'static str> {
    use libghostty_vt::mouse::Shape;
    Ok(match shape {
        Shape::Default => "default",
        Shape::ContextMenu => "context-menu",
        Shape::Help => "help",
        Shape::Pointer => "pointer",
        Shape::Progress => "progress",
        Shape::Wait => "wait",
        Shape::Cell => "cell",
        Shape::Crosshair => "crosshair",
        Shape::Text => "text",
        Shape::VerticalText => "vertical-text",
        Shape::Alias => "alias",
        Shape::Copy => "copy",
        Shape::Move => "move",
        Shape::NoDrop => "no-drop",
        Shape::NotAllowed => "not-allowed",
        Shape::Grab => "grab",
        Shape::Grabbing => "grabbing",
        Shape::AllScroll => "all-scroll",
        Shape::ColResize => "col-resize",
        Shape::RowResize => "row-resize",
        Shape::NResize => "n-resize",
        Shape::EResize => "e-resize",
        Shape::SResize => "s-resize",
        Shape::WResize => "w-resize",
        Shape::NeResize => "ne-resize",
        Shape::NwResize => "nw-resize",
        Shape::SeResize => "se-resize",
        Shape::SwResize => "sw-resize",
        Shape::EwResize => "ew-resize",
        Shape::NsResize => "ns-resize",
        Shape::NeswResize => "nesw-resize",
        Shape::NwseResize => "nwse-resize",
        Shape::ZoomIn => "zoom-in",
        Shape::ZoomOut => "zoom-out",
        _ => return Err("unsupported native mouse pointer shape".into()),
    })
}

pub fn optional_text(bytes: &[u8]) -> Option<String> {
    (!bytes.is_empty()).then(|| String::from_utf8_lossy(bytes).into_owned())
}

pub fn rgb(color: Rgb) -> u32 {
    ((color.r as u32) << 16) | ((color.g as u32) << 8) | color.b as u32
}

pub struct Renderer {
    pub(super) native: RenderState<'static>,
    rows: RowIterator<'static>,
    cells: CellIterator<'static>,
    pub images: images::Images,
    pub frame: Frame,
}

impl Renderer {
    pub fn new() -> Result<Self> {
        Ok(Self {
            native: RenderState::new().map_err(|e| e.to_string())?,
            rows: RowIterator::new().map_err(|e| e.to_string())?,
            cells: CellIterator::new().map_err(|e| e.to_string())?,
            images: images::Images::new()?,
            frame: Frame {
                image_screen: 1,
                ..Frame::default()
            },
        })
    }

    pub fn set_overscan(&mut self, options: FrameOptions) -> Result<()> {
        let current = self.native.overscan_request().map_err(|e| e.to_string())?;
        if current.above != options.overscan_above || current.below != options.overscan_below {
            self.native
                .set_overscan(Overscan {
                    above: options.overscan_above,
                    below: options.overscan_below,
                })
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    pub fn update(
        &mut self,
        terminal: &Terminal<'static, 'static>,
        force: bool,
        screen_changed: bool,
        revision: u64,
        materialize: bool,
    ) -> Result<bool> {
        self.frame.synchronized_output = terminal
            .mode(libghostty_vt::mode::Mode::SYNC_OUTPUT)
            .map_err(|e| e.to_string())?;
        self.frame.mouse_shape = mouse_shape(terminal.mouse_shape().map_err(|e| e.to_string())?)?;
        let snapshot = self.native.update(terminal).map_err(|e| e.to_string())?;
        if force || screen_changed {
            snapshot.set_dirty(Dirty::Full).map_err(|e| e.to_string())?;
        }
        let columns = u32::from(snapshot.cols().map_err(|e| e.to_string())?);
        let rows = u32::from(snapshot.rows().map_err(|e| e.to_string())?);
        let dimensions_changed = columns != self.frame.columns || rows != self.frame.rows;
        let captured = snapshot.overscan().map_err(|e| e.to_string())?;
        let capture_changed = captured.above != self.frame.overscan_above
            || captured.below != self.frame.overscan_below;
        if capture_changed {
            snapshot.set_dirty(Dirty::Full).map_err(|e| e.to_string())?;
        }
        if dimensions_changed {
            snapshot.set_dirty(Dirty::Full).map_err(|e| e.to_string())?;
        }
        let dirty = snapshot.dirty().map_err(|e| e.to_string())? != Dirty::Clean;
        let images_changed = self.images.update(
            &snapshot,
            terminal,
            screen_changed || dimensions_changed || capture_changed,
            &mut self.frame.placements,
        )?;
        if screen_changed {
            self.frame.image_screen = self.frame.image_screen.wrapping_add(1);
        }
        self.frame.image_storage_generation = self.images.storage_generation;
        self.frame.image_placements_generation = self.images.generation.unwrap_or(0);
        self.frame.columns = columns;
        self.frame.rows = rows;
        self.frame.overscan_above = captured.above;
        self.frame.overscan_below = captured.below;
        let colors = snapshot.colors().map_err(|e| e.to_string())?;
        self.frame.background = rgb(colors.background);
        // Native dirty flags accumulate until a frame client consumes the rows.
        if materialize {
            self.frame
                .lines
                .resize_with(rows as usize, FrameRow::default);
            self.frame.overscan_lines.resize_with(
                usize::from(captured.above) + usize::from(captured.below),
                FrameRow::default,
            );
            let mut rows_iter = self.rows.update(&snapshot).map_err(|e| e.to_string())?;
            while let Some((_, row)) = rows_iter.next_dirty() {
                let viewport_y = row.viewport_y().map_err(|e| e.to_string())?;
                let line = if viewport_y >= 0 && viewport_y < rows as i32 {
                    &mut self.frame.lines[viewport_y as usize]
                } else {
                    let index = if viewport_y < 0 {
                        viewport_y + i32::from(captured.above)
                    } else {
                        i32::from(captured.above) + viewport_y - rows as i32
                    };
                    let Some(line) = usize::try_from(index)
                        .ok()
                        .and_then(|index| self.frame.overscan_lines.get_mut(index))
                    else {
                        return Err("native overscan row lies outside the captured range".into());
                    };
                    line
                };
                line.index =
                    (viewport_y >= 0 && viewport_y < rows as i32).then_some(viewport_y as u32);
                line.viewport_y = viewport_y;
                line.id = Some(row.id().map_err(|e| e.to_string())?);
                line.revision = revision;
                line.wrapped = row
                    .raw_row()
                    .and_then(|r| r.is_wrapped())
                    .map_err(|e| e.to_string())?;
                line.cells.resize_with(columns as usize, FrameCell::default);
                let selection = row.selection().map_err(|e| e.to_string())?;
                let mut cells_iter = self.cells.update(row).map_err(|e| e.to_string())?;
                let mut column = 0usize;
                while let Some(cell) = cells_iter.next() {
                    if column >= columns as usize {
                        break;
                    }
                    let target = &mut line.cells[column];
                    target.width = match cell
                        .raw_cell()
                        .and_then(|c| c.wide())
                        .map_err(|e| e.to_string())?
                    {
                        CellWide::Narrow => 1,
                        CellWide::Wide => 2,
                        CellWide::SpacerTail | CellWide::SpacerHead => 0,
                    };
                    let style = cell.style().map_err(|e| e.to_string())?;
                    let mut fg = cell
                        .fg_color()
                        .map_err(|e| e.to_string())?
                        .unwrap_or(colors.foreground);
                    let mut bg = cell
                        .bg_color()
                        .map_err(|e| e.to_string())?
                        .unwrap_or(colors.background);
                    if style.inverse {
                        std::mem::swap(&mut fg, &mut bg);
                    }
                    if style.faint {
                        fg = Rgb {
                            r: fg.r / 2,
                            g: fg.g / 2,
                            b: fg.b / 2,
                        };
                    }
                    if style.invisible {
                        fg = bg;
                    }
                    target.fg = rgb(fg);
                    target.bg = rgb(bg);
                    cell.graphemes_utf8(&mut target.text)
                        .map_err(|e| e.to_string())?;
                    if target.width == 0 {
                        target.text.clear();
                    } else if target.text.is_empty() {
                        target.text.push(' ');
                    }
                    target.bold = style.bold;
                    target.italic = style.italic;
                    target.faint = style.faint;
                    target.blink = style.blink;
                    target.inverse = style.inverse;
                    target.invisible = style.invisible;
                    target.strikethrough = style.strikethrough;
                    target.overline = style.overline;
                    target.underline = match style.underline {
                        Underline::None => "none",
                        Underline::Single => "single",
                        Underline::Double => "double",
                        Underline::Curly => "curly",
                        Underline::Dotted => "dotted",
                        Underline::Dashed => "dashed",
                        _ => return Err("unsupported native underline style".into()),
                    };
                    target.underline_color = match style.underline_color {
                        StyleColor::None => None,
                        StyleColor::Rgb(color) => Some(rgb(color)),
                        StyleColor::Palette(index) => Some(rgb(colors.palette[index.0 as usize])),
                    };
                    target.selected = selection.as_ref().is_some_and(|range| {
                        column >= range.start_x as usize && column <= range.end_x as usize
                    });
                    target.image_placeholder = target.text.starts_with('\u{10eeee}');
                    column += 1;
                }
            }
        }
        let cursor = snapshot.cursor().map_err(|e| e.to_string())?;
        self.frame.cursor = Cursor {
            column: cursor.viewport.map_or(0, |point| point.x.into()),
            row: cursor.viewport.map_or(0, |point| point.y.into()),
            visible: cursor.visible && cursor.viewport.is_some(),
            style: match cursor.visual_style {
                CursorStyle::Block => "block",
                CursorStyle::Bar => "bar",
                CursorStyle::Underline => "underline",
                CursorStyle::BlockHollow => "hollow",
                _ => return Err("unsupported native cursor style".into()),
            },
            blink: cursor.blinking,
            color: snapshot.cursor_color().map_err(|e| e.to_string())?.map(rgb),
            password_input: cursor.password_input,
            wide_tail: cursor.viewport.is_some_and(|point| point.at_wide_tail),
        };
        if materialize {
            snapshot.clean().map_err(|e| e.to_string())?;
        }
        Ok(dirty || images_changed || dimensions_changed)
    }
}
