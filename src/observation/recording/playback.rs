use super::{Event, Recording};
use crate::{Result, Session, SessionOptions};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

/// Process-free playback. Input events are metadata and never reach a transport.
/// The host schedules `tick` with `next_deadline`; playback creates no timer thread.
pub struct Playback {
    recording: Arc<Recording>,
    options: SessionOptions,
    session: Session,
    event_index: usize,
    position: Duration,
    speed: f64,
    playing: bool,
    last_tick: Instant,
    exit_code: Option<i32>,
}

impl Playback {
    pub fn new(recording: Recording, options: SessionOptions) -> Result<Self> {
        Self::from_shared(Arc::new(recording), options)
    }

    /// Independent replay state over one immutable timeline, without copying payloads.
    pub fn from_shared(recording: Arc<Recording>, options: SessionOptions) -> Result<Self> {
        recording.validate()?;
        let session = recording.checkpoints[0].restore(options.clone())?;
        let mut playback = Self {
            recording,
            options,
            session,
            event_index: 1,
            position: Duration::ZERO,
            speed: 1.0,
            playing: false,
            last_tick: Instant::now(),
            exit_code: None,
        };
        playback.apply_until(Duration::ZERO)?;
        Ok(playback)
    }

    pub fn session(&self) -> &Session {
        &self.session
    }
    /// Use for inspection and view operations. Feeding new output changes replay state.
    pub fn session_mut(&mut self) -> &mut Session {
        &mut self.session
    }
    pub fn recording(&self) -> &Recording {
        &self.recording
    }
    /// Share the immutable timeline with another independent playback.
    pub fn shared_recording(&self) -> Arc<Recording> {
        Arc::clone(&self.recording)
    }
    pub fn position(&self) -> Duration {
        self.position
    }
    pub fn duration(&self) -> Duration {
        self.recording.duration()
    }
    pub fn speed(&self) -> f64 {
        self.speed
    }
    pub fn is_playing(&self) -> bool {
        self.playing
    }
    pub fn is_finished(&self) -> bool {
        self.event_index == self.recording.events.len()
    }
    pub fn exit_code(&self) -> Option<i32> {
        self.exit_code
    }

    pub fn play(&mut self) {
        if !self.playing && !self.is_finished() {
            self.last_tick = Instant::now();
            self.playing = true;
        }
    }

    pub fn pause(&mut self) -> Result<()> {
        self.tick()?;
        self.playing = false;
        Ok(())
    }

    /// Account for elapsed time at the old speed before switching rates.
    pub fn set_speed(&mut self, speed: f64) -> Result<()> {
        if !speed.is_finite() || speed <= 0.0 {
            return Err(crate::Error::invalid(
                "playback speed must be finite and positive",
            ));
        }
        self.tick()?;
        self.speed = speed;
        Ok(())
    }

    pub fn tick(&mut self) -> Result<bool> {
        let now = Instant::now();
        let elapsed = now.saturating_duration_since(self.last_tick);
        self.last_tick = now;
        self.advance(elapsed)
    }

    /// Advance a playing recording with a host-provided elapsed duration.
    /// This also permits deterministic playback without wall-clock sleeps.
    pub fn advance(&mut self, elapsed: Duration) -> Result<bool> {
        self.last_tick = Instant::now();
        if !self.playing {
            return Ok(false);
        }
        let seconds = elapsed.as_secs_f64() * self.speed;
        let remaining = self.duration().saturating_sub(self.position);
        let target = if seconds >= remaining.as_secs_f64() {
            self.duration()
        } else {
            self.position
                .saturating_add(Duration::try_from_secs_f64(seconds).map_err(crate::Error::data)?)
                .min(self.duration())
        };
        self.apply_until(target)
    }

    /// Restore the nearest preceding native checkpoint, then replay its suffix.
    /// A failed restore leaves the current playback untouched.
    pub fn seek(&mut self, position: Duration) -> Result<()> {
        let target = position.min(self.duration());
        let checkpoint_index = self
            .recording
            .checkpoints
            .partition_point(|checkpoint| checkpoint.at <= target)
            - 1;
        let checkpoint = &self.recording.checkpoints[checkpoint_index];
        let mut session = checkpoint.restore(self.options.clone())?;
        let mut event_index = checkpoint.event_index;
        let mut exit_code = checkpoint.exit_code;
        while let Some(event) = self
            .recording
            .events
            .get(event_index)
            .filter(|event| event.at <= target)
        {
            apply_event(&mut session, &event.kind, &mut exit_code)?;
            event_index += 1;
        }
        self.session = session;
        self.event_index = event_index;
        self.exit_code = exit_code;
        self.position = target;
        self.last_tick = Instant::now();
        if self.is_finished() {
            self.playing = false;
        }
        Ok(())
    }

    /// Next actual event deadline, scaled by the selected speed.
    pub fn next_deadline(&self) -> Option<Instant> {
        if !self.playing {
            return None;
        }
        let event = self.recording.events.get(self.event_index)?;
        let seconds = event.at.saturating_sub(self.position).as_secs_f64() / self.speed;
        let delay = Duration::try_from_secs_f64(seconds).ok()?;
        self.last_tick.checked_add(delay)
    }

    fn apply_until(&mut self, target: Duration) -> Result<bool> {
        let previous_index = self.event_index;
        while let Some(event) = self
            .recording
            .events
            .get(self.event_index)
            .filter(|event| event.at <= target)
        {
            apply_event(&mut self.session, &event.kind, &mut self.exit_code)?;
            self.event_index += 1;
        }
        self.position = target;
        if self.is_finished() {
            self.playing = false;
        }
        Ok(previous_index != self.event_index)
    }
}

pub(super) fn apply_event(
    session: &mut Session,
    event: &Event,
    exit_code: &mut Option<i32>,
) -> Result<()> {
    match event {
        Event::Output { bytes } => session.feed(bytes),
        Event::Resize { size } => {
            session.resize(size.columns, size.rows, size.cell_width, size.cell_height)
        }
        Event::Exited { code } => {
            *exit_code = Some(*code);
            Ok(())
        }
        Event::Started | Event::Stopped | Event::Input { .. } | Event::Marker { .. } => Ok(()),
    }
}
