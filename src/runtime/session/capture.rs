use super::Session;
use crate::{
    PtySize, Result,
    recording::{Options, Recording, SessionRecorder},
};
use std::{
    fs::File,
    io::{self, Read, Seek},
};

impl Session {
    /// Start with a snapshot of the current terminal. Output may include echoed
    /// input, even when explicit input capture is disabled.
    pub fn start_recording(&mut self, options: Options) -> Result<()> {
        if self.is_recording() {
            return Err("session is already recording".into());
        }
        let size = PtySize::new(self.columns, self.rows, self.cell_width, self.cell_height)?;
        let initial_viewport_row = if self.terminal.viewport_active()? {
            None
        } else {
            Some(
                usize::try_from(self.terminal.scrollbar()?.offset)
                    .map_err(|_| "viewport offset exceeds native range")?,
            )
        };
        let mut recorder = SessionRecorder::new(
            self.snapshot()?,
            Some(self.checkpoint_continuation()?),
            size,
            options,
            initial_viewport_row,
        )?;
        if let Some(code) = self.exit_code {
            recorder.exited(code);
        }
        self.effects.borrow_mut().recording = Some(Box::new(recorder));
        Ok(())
    }

    pub fn is_recording(&self) -> bool {
        self.effects.borrow().recording.is_some()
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
            }
        };
        if let Err(error) = capture() {
            self.recording_error(error.to_string());
        }
    }
}
