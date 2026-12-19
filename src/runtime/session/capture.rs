use super::Session;
use crate::{
    PtySize, Result,
    recording::{Options, Recording, RetentionLimits, RetentionStatus, SessionRecorder},
};
use std::{
    fs::File,
    io::{self, Read, Seek},
};

impl Session {
    // Replay observes termination without changing transport state or delivering input.
    pub(crate) fn observe_recorded_exit(&self, code: i32) {
        self.effects
            .borrow_mut()
            .apply_intelligence(crate::Event::Exited(code));
    }

    /// Capture to a new owner-only file with a bounded, nonblocking file worker.
    /// Startup, handle flush, and `stop_stream` wait for durability; callbacks never wait.
    /// Initial native state and output can expose secrets, including echoed input.
    pub fn start_durable_recording(
        &mut self,
        path: impl AsRef<std::path::Path>,
        options: crate::recording::JournalOptions,
    ) -> Result<crate::recording::JournalHandle> {
        self.prepare_journal()?;
        let initial = self.journal_initial_state()?;
        let writer = crate::recording::JournalWriter::create(path, &initial, options)?;
        self.install_journal(writer, options)
    }

    /// Incremental capture to caller-owned storage. Each frame calls `Write::flush`.
    /// Use `start_durable_recording` when file synchronization is required.
    pub fn start_recording_to(
        &mut self,
        writer: impl std::io::Write + 'static,
        options: crate::recording::JournalOptions,
    ) -> Result<crate::recording::JournalHandle> {
        self.prepare_journal()?;
        let initial = self.journal_initial_state()?;
        let writer = crate::recording::JournalWriter::new(writer, &initial, options)?;
        self.install_journal(writer, options)
    }

    fn install_journal<W: std::io::Write + 'static>(
        &mut self,
        mut writer: crate::recording::JournalWriter<W>,
        options: crate::recording::JournalOptions,
    ) -> Result<crate::recording::JournalHandle> {
        writer.expect_image_transfers();
        if let Some(code) = self.exit_code {
            crate::stream::Sink::event(
                &mut writer,
                crate::stream::Event {
                    sequence: 1,
                    at: std::time::Instant::now(),
                    data: crate::stream::Data::Exit(crate::ProcessTermination::Exited { code }),
                },
            )?;
        }
        let handle = writer.handle();
        self.start_stream_with_images(Self::journal_stream_options(options), writer)?;
        Ok(handle)
    }

    fn prepare_journal(&self) -> Result<()> {
        let mut effects = self.effects.borrow_mut();
        effects.stream.check()?;
        if effects.stream.primary_active() {
            return Err("a stream sink is already installed".into());
        }
        Ok(())
    }

    fn journal_stream_options(options: crate::recording::JournalOptions) -> crate::stream::Options {
        crate::stream::Options {
            input: options.record_input,
            replies: options.record_replies,
            delivery: false,
        }
    }

    fn journal_initial_state(&mut self) -> Result<Recording> {
        let size = PtySize::new(self.columns, self.rows, self.cell_width, self.cell_height)?;
        let initial_viewport_row = self.recording_viewport_row()?;
        Ok(SessionRecorder::new(
            self.snapshot()?,
            Some(self.checkpoint_continuation()?),
            size,
            Options::default(),
            initial_viewport_row,
        )?
        .finish())
    }

    fn recording_viewport_row(&self) -> Result<Option<usize>> {
        if self.terminal.viewport_active()? {
            Ok(None)
        } else {
            Ok(Some(
                usize::try_from(self.terminal.scrollbar()?.offset)
                    .map_err(|_| "viewport offset exceeds native range")?,
            ))
        }
    }

    /// Start with a snapshot of the current terminal. Output may include echoed
    /// input, even when explicit input capture is disabled.
    pub fn start_recording(&mut self, options: Options) -> Result<()> {
        self.start_recording_inner(options, None)
    }

    /// Stop capture before retained events or checkpoint buffers exceed a limit.
    /// Retrieve the replayable prefix with `stop_recording` after an automatic stop.
    pub fn start_recording_with_limits(
        &mut self,
        options: Options,
        limits: RetentionLimits,
    ) -> Result<()> {
        self.start_recording_inner(options, Some(limits))
    }

    fn start_recording_inner(
        &mut self,
        options: Options,
        limits: Option<RetentionLimits>,
    ) -> Result<()> {
        if self.effects.borrow().recording.is_some() {
            return Err("session already has a recording; call stop_recording first".into());
        }
        let size = PtySize::new(self.columns, self.rows, self.cell_width, self.cell_height)?;
        let initial_viewport_row = self.recording_viewport_row()?;
        let snapshot = self.snapshot()?;
        let continuation = Some(self.checkpoint_continuation()?);
        let mut recorder = match limits {
            Some(limits) => SessionRecorder::new_with_limits(
                snapshot,
                continuation,
                size,
                options,
                initial_viewport_row,
                Some(limits),
            )?,
            None => {
                SessionRecorder::new(snapshot, continuation, size, options, initial_viewport_row)?
            }
        };
        if let Some(code) = self.exit_code {
            recorder.exited(code);
        }
        self.effects.borrow_mut().recording = Some(Box::new(recorder));
        Ok(())
    }

    /// False after an automatic retention stop, even before the recording is taken.
    pub fn is_recording(&self) -> bool {
        self.effects
            .borrow()
            .recording
            .as_ref()
            .is_some_and(|recorder| recorder.is_active())
    }

    /// Includes stopped capture until `stop_recording` takes the recording.
    pub fn recording_status(&self) -> Option<RetentionStatus> {
        self.effects
            .borrow()
            .recording
            .as_ref()
            .map(|recorder| recorder.status())
    }

    /// Take the timeline without closing the session or changing its viewport.
    pub fn stop_recording(&mut self) -> Option<Recording> {
        self.effects
            .borrow_mut()
            .recording
            .take()
            .map(|recorder| recorder.finish())
    }

    pub(super) fn record_change(&mut self, change: impl FnOnce(&mut SessionRecorder)) {
        {
            let mut effects = self.effects.borrow_mut();
            let Some(recorder) = &mut effects.recording else {
                return;
            };
            change(recorder);
            if !recorder.checkpoint_due() {
                return;
            }
        }
        // A checkpoint is a seek accelerator. A failed snapshot must never
        // interrupt an already accepted output stream or cause a duplicate write.
        let checkpoint = self
            .snapshot()
            .and_then(|snapshot| Ok((snapshot, self.checkpoint_continuation()?)));
        match checkpoint {
            Ok((snapshot, continuation)) => self
                .effects
                .borrow_mut()
                .recording
                .as_mut()
                .unwrap()
                .checkpoint(snapshot, continuation),
            Err(error) => self.recording_error(error.to_string()),
        }
    }

    pub(super) fn recording_error(&self, error: String) {
        self.effects
            .borrow_mut()
            .push("recording_error", serde_json::json!({"error":error}));
    }

    pub(super) fn record_input(&self, bytes: &[u8]) {
        if !bytes.is_empty()
            && let Some(recorder) = &mut self.effects.borrow_mut().recording
        {
            recorder.input(bytes);
        }
    }

    // Only reread the anonymous spool after delivery, and only with consent.
    pub(super) fn record_batch(&self, batch: &mut File) {
        if !self
            .effects
            .borrow()
            .recording
            .as_ref()
            .is_some_and(|r| r.records_input())
        {
            return;
        }
        let mut capture = || -> io::Result<()> {
            batch.rewind()?;
            let mut buffer = [0; 8192];
            loop {
                let n = batch.read(&mut buffer)?;
                if n == 0 {
                    return Ok(());
                }
                self.record_input(&buffer[..n]);
                if !self.is_recording() {
                    return Ok(());
                }
            }
        };
        if let Err(error) = capture() {
            self.recording_error(error.to_string());
        }
    }
}
