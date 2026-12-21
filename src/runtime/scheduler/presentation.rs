use super::{Mutation, Scheduler};
use crate::{Error, Result, Session, SessionId};
use std::time::Duration;
use web_time::Instant;

/// Presentation state for one exact session identity and one renderer.
/// Keep this state while hidden. Call `invalidate` after renderer or surface changes.
/// Failed attempts retain readiness; the host decides when to retry.
#[derive(Debug)]
pub struct PresentationSchedule {
    id: SessionId,
    revision: Option<u64>,
    deadline: Option<Instant>,
}

impl PresentationSchedule {
    fn missing(&self) -> Error {
        Error::invalid(format!(
            "presentation session {} is no longer scheduled",
            self.id
        ))
    }

    pub fn new(id: SessionId) -> Self {
        Self {
            id,
            revision: None,
            deadline: None,
        }
    }

    pub fn session_id(&self) -> SessionId {
        self.id
    }

    /// Renderer pacing deadline from the last successful presentation attempt.
    pub fn next_deadline(&self) -> Option<Instant> {
        self.deadline
    }

    pub fn invalidate(&mut self) {
        self.revision = None;
        self.deadline = None;
    }
}

impl Scheduler {
    /// Access presentation state without requeueing an unchanged session.
    /// Native events remain in the session unless the callback explicitly drains them.
    /// Real VT changes and identity replacement retain normal mutation scheduling.
    /// Do not change the session waker here; use `with_session` for host mutations.
    pub fn with_presentation<R>(
        &mut self,
        id: SessionId,
        present: impl FnOnce(&mut Session) -> R,
    ) -> Option<(SessionId, R)> {
        let revision = self.sessions.get(&id)?.session.revision();
        let mutation = Mutation {
            scheduler: self,
            id,
            presentation_revision: Some(revision),
        };
        let session = &mut mutation.scheduler.sessions.get_mut(&id).unwrap().session;
        let result = present(session);
        Some((session.id(), result))
    }

    /// Combine native maintenance and renderer timing for an external event loop.
    /// Service native readiness and test `presentation_ready` before arming this timer.
    pub fn presentation_deadline(
        &self,
        schedule: &PresentationSchedule,
    ) -> Result<Option<Instant>> {
        self.session(schedule.id)
            .ok_or_else(|| schedule.missing())?;
        Ok(match (self.next_deadline(), schedule.deadline) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        })
    }

    /// A missing or replaced session is an error, never readiness for its replacement.
    pub fn presentation_ready(
        &self,
        schedule: &PresentationSchedule,
        now: Instant,
    ) -> Result<bool> {
        let session = self
            .session(schedule.id)
            .ok_or_else(|| schedule.missing())?;
        Ok(schedule.revision != Some(session.revision())
            || schedule.deadline.is_some_and(|due| due <= now))
    }

    /// Present on the owner thread and record timing only after success.
    /// The callback returns its value and the renderer's next absolute deadline.
    /// Call `service` first; presentation does not parse queued PTY output.
    pub fn present<R>(
        &mut self,
        schedule: &mut PresentationSchedule,
        present: impl FnOnce(&mut Session) -> Result<(R, Option<Instant>)>,
    ) -> Result<R> {
        let (id, result) = self
            .with_presentation(schedule.id, present)
            .ok_or_else(|| schedule.missing())?;
        let (value, deadline) = result?;
        if id != schedule.id {
            return Err(schedule.missing());
        }
        schedule.revision = Some(self.session(id).unwrap().revision());
        schedule.deadline = deadline;
        Ok(value)
    }

    /// Wait for native work, host requests, or this renderer's pacing deadline.
    /// Ready presentation returns immediately. No recurring timer or self-wake is installed.
    pub fn wait_for_presentation(
        &mut self,
        schedule: &PresentationSchedule,
        timeout: Option<Duration>,
    ) -> Result<bool> {
        if self.presentation_ready(schedule, Instant::now())? {
            return Ok(true);
        }
        let limit = timeout.and_then(|duration| Instant::now().checked_add(duration));
        let deadline = match (limit, schedule.deadline) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let native_ready = self.wait_until(deadline);
        Ok(native_ready || self.presentation_ready(schedule, Instant::now())?)
    }

    /// Render and consume on the owner thread without idle session self-wakes.
    /// Native events stay available to the host.
    /// Failed rendering or consumption leaves presentation readiness unchanged.
    #[cfg(feature = "native-offscreen")]
    pub fn present_gpu<R>(
        &mut self,
        schedule: &mut PresentationSchedule,
        gpu: &mut libghostty_vt::offscreen::GpuRenderer,
        consume: impl FnOnce(Option<libghostty_vt::offscreen::GpuFrame<'_>>) -> Result<R>,
    ) -> Result<R> {
        self.present(schedule, |session| {
            let value = consume(session.render_gpu(gpu)?)?;
            Ok((value, session.gpu_deadline(gpu)))
        })
    }
}

#[cfg(test)]
mod tests;
