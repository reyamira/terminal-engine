use super::{CheckedWriter, Session, launch::Backend};
#[cfg(feature = "pty")]
use crate::pty;
use crate::{
    CursorDefaults, GestureOptions, KeyboardOptions, Result, SessionId, SessionMode,
    SessionOptions, transport::Outbound, validate_size, vt,
};
use libghostty_vt::{
    Terminal,
    key::{Encoder, Event},
    mouse,
    render::RenderState,
    search::{MatchBuffer, Search},
    selection::gesture,
};
use serde_json::json;
#[cfg(feature = "pty")]
use std::sync::{Arc, atomic::Ordering};
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

#[cfg(feature = "pty")]
pub(super) struct OutputTurn {
    remaining: usize,
}

#[cfg(feature = "pty")]
impl OutputTurn {
    pub(super) fn has_remaining(&self) -> bool {
        self.remaining != 0
    }

    pub(super) fn consume(&mut self, session: &mut Session) -> Result<bool> {
        if !self.has_remaining() {
            return Ok(false);
        }
        let count = session.consume_output()?;
        self.remaining = self.remaining.saturating_sub(count);
        Ok(count != 0)
    }
}

impl Session {
    /// Restore source geometry and VT state under the caller's current policy.
    /// Native restore evicts older images when the chosen budget cannot hold them.
    pub fn restore(bytes: &[u8], options: SessionOptions) -> Result<Self> {
        if bytes.is_empty() {
            return Err("snapshot must not be empty".into());
        }
        #[cfg(feature = "png")]
        vt::png_setup()?;
        let mut terminal = vt::decode_snapshot(
            bytes,
            options.image_storage_limit,
            None,
            options.scrollback_max_bytes,
            options.scrollback_max_lines,
        )?;
        let columns = u32::from(terminal.cols()?);
        let rows = u32::from(terminal.rows()?);
        let cell_width = terminal.width_px()? / columns;
        let cell_height = terminal.height_px()? / rows;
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

    pub(super) fn from_terminal(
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
        vt::callbacks(&mut terminal, &effects, outbound.clone(), options)?;
        let columns = terminal.cols()?.into();
        let rows = terminal.rows()?.into();
        let cwd = vt::optional_text(terminal.pwd()?).or(cwd);
        let search = Search::new(&terminal)?;
        let mut session = Self {
            id: SessionId(uuid::Uuid::new_v4()),
            resources: Default::default(),
            views: Default::default(),
            outbound,
            reply_policy: options.reply_policy,
            title_report_enabled: options.title_report_enabled,
            terminal,
            #[cfg(feature = "pty")]
            pty,
            #[cfg(feature = "pty")]
            shutdown: None,
            effects,
            search,
            native_render: RenderState::new()?,
            renderer: vt::Renderer::new()?,
            encoder: Encoder::new()?,
            key_event: Event::new()?,
            keyboard_options: KeyboardOptions::default(),
            cursor_defaults: CursorDefaults::default(),
            mouse_encoder: mouse::Encoder::new()?,
            mouse_event: mouse::Event::new()?,
            mouse_buttons: 0,
            interaction_owner: None,
            encoded: Vec::with_capacity(128),
            gesture: gesture::Gesture::new()?,
            gesture_owner: None,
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
            #[cfg(any(
                feature = "native-offscreen",
                feature = "render-cpu",
                feature = "render-gpu"
            ))]
            gpu_activity: 1,
            scrollback_rows: 0,
            viewport_offset: 0,
            alternate_screen: false,
            exit_code: None,
            exit_finalized: false,
            pending: true,
            force_frame: true,
        };
        session.set_intelligence_retention(options.intelligence_retention);
        session.mouse_encoder.set_track_last_cell(true);
        session.refresh()?;
        Ok(session)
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

    #[cfg(feature = "pty")]
    pub(super) fn begin_output_turn(&self) -> OutputTurn {
        OutputTurn {
            remaining: self.begin_tick(),
        }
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
        let Some(chunk) = self.pty.as_ref().and_then(pty::Pty::take_output) else {
            return Ok(0);
        };
        let result = self.ingest(&chunk.bytes[..chunk.used], &chunk.reads, None);
        let used = chunk.used;
        self.pty.as_ref().unwrap().recycle_output(chunk);
        result?;
        self.pty.as_ref().unwrap().applied_output(used);
        Ok(used)
    }

    /// Finish deferred native state and service animation or exit deadlines.
    pub fn finish_tick(&mut self) -> Result<bool> {
        #[cfg(feature = "pty")]
        self.service_shutdown()?;
        let changed = self.refresh()?;
        self.check_reply()?;
        Ok(changed)
    }

    pub fn next_deadline(&self) -> Option<Instant> {
        let animation = self
            .animation_due
            .and_then(|ms| self.clock.checked_add(Duration::from_millis(ms)));
        #[cfg(feature = "pty")]
        if let Some(shutdown) = &self.shutdown {
            return Some(animation.map_or(shutdown.deadline(), |at| at.min(shutdown.deadline())));
        }
        animation
    }

    pub fn tick(&mut self) -> Result<bool> {
        #[cfg(feature = "pty")]
        {
            let mut turn = self.begin_output_turn();
            while turn.consume(self)? {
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

    /// Whether the owned or host-provided transport still accepts input.
    pub fn is_alive(&self) -> bool {
        self.mode() != SessionMode::Replay && self.outbound.exit_code().is_none()
    }

    fn ingest(
        &mut self,
        bytes: &[u8],
        reads: &[(usize, Instant)],
        images: Option<&[crate::ImageTransfer]>,
    ) -> Result<()> {
        let started = Instant::now();
        let capture_images = self.effects.borrow().stream.captures_images();
        #[cfg(feature = "recording")]
        let capture_images = capture_images || self.is_recording();
        let mut acquired = Vec::new();
        if self.effects.borrow().stream.active() {
            let mut start = 0;
            for &(end, at) in reads {
                let part = &bytes[start..end];
                self.effects.borrow_mut().stream.output(at, part);
                let transfers = images.map(|images| {
                    let begin = images.partition_point(|image| image.offset <= start);
                    let finish = images.partition_point(|image| image.offset <= end);
                    &images[begin..finish]
                });
                let part_images = vt::write(
                    &mut self.terminal,
                    &self.effects,
                    part,
                    &mut self.views,
                    transfers,
                    start,
                    capture_images,
                )?;
                self.effects.borrow_mut().stream.images(&part_images);
                #[cfg(feature = "recording")]
                if self.is_recording() {
                    let mut part_images = part_images;
                    for transfer in &mut part_images {
                        transfer.offset += start;
                    }
                    if acquired.is_empty() {
                        acquired = part_images;
                    } else {
                        acquired.extend(part_images);
                    }
                }
                start = end;
            }
        } else {
            acquired = vt::write(
                &mut self.terminal,
                &self.effects,
                bytes,
                &mut self.views,
                images,
                0,
                capture_images,
            )?;
        }
        {
            let mut effects = self.effects.borrow_mut();
            effects.applied_bytes = effects.applied_bytes.saturating_add(bytes.len() as u64);
        }
        self.resources.record_ingest(bytes.len(), started.elapsed());
        #[cfg(feature = "recording")]
        self.record_change(|recorder| recorder.output_with_images(bytes, acquired));
        #[cfg(not(feature = "recording"))]
        drop(acquired);
        #[cfg(feature = "automation")]
        {
            self.last_output = Some(Instant::now());
        }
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
        self.feed_at(bytes, Instant::now())
    }

    /// Feed with the original host read time. Sequence numbers, not timestamps,
    /// define the order of effects when earlier reads sat in a queue.
    pub fn feed_at(&mut self, bytes: &[u8], read_at: Instant) -> Result<()> {
        self.feed_at_inner(bytes, read_at, None)
    }

    pub(super) fn feed_images(
        &mut self,
        bytes: &[u8],
        images: &[crate::ImageTransfer],
    ) -> Result<()> {
        self.feed_at_inner(bytes, Instant::now(), Some(images))
    }

    fn feed_at_inner(
        &mut self,
        bytes: &[u8],
        read_at: Instant,
        images: Option<&[crate::ImageTransfer]>,
    ) -> Result<()> {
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
        self.ingest(bytes, &[(bytes.len(), read_at)], images)?;
        self.refresh()?;
        self.check_reply()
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
        self.terminal.encode_snapshot(&mut writer)?;
        Ok(writer.bytes)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // Host shutdown disarms the handler before owned child termination.
        // Only explicit closure invokes close(); handler Drop belongs to the host.
        #[cfg(feature = "pty")]
        self.effects.borrow_mut().resume.take();
        #[cfg(feature = "pty")]
        if let (Some(shutdown), Some(pty)) = (self.shutdown.take(), &self.pty) {
            let _ = shutdown.kill(pty);
        }
        self.gesture.reset(&self.terminal);
    }
}
