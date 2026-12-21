use super::{Cancel, Condition, Error, Poll, Wait, driver::check_updates};
use crate::{Scheduler, Session, SessionId, SessionUpdate};
use std::time::Duration;
use web_time::Instant;

/// Cheap invalidation key. Reading it does not capture terminal text or query processes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct EvaluationKey {
    frame: u64,
    output: u64,
    signal: u64,
    alive: bool,
    drained: bool,
    event: u64,
    pending: usize,
}

impl EvaluationKey {
    pub(super) fn capture(session: &Session) -> Self {
        let (output, signal) = session.activity_revisions();
        Self {
            frame: session.revision(),
            output,
            signal,
            alive: session.is_alive(),
            drained: session.output_drained(),
            pending: session.pending_output_bytes(),
            event: session.event_cursor(),
        }
    }
}

/// Reusable, event-directed observation of one condition and one session.
/// The initial poll checks current state. Later polls only capture after an
/// invalidation or condition timer. A matching revision is emitted at most once.
/// Explicit transition cursors advance after delivery; history gaps remain errors.
/// The total lifetime deadline and cancellation handle never reset after a match.
pub struct Subscription {
    wait: Wait,
    key: Option<EvaluationKey>,
    next: Instant,
}

impl Subscription {
    pub fn new(
        scheduler: &Scheduler,
        id: SessionId,
        condition: Condition,
        timeout: Duration,
    ) -> Result<Self, Error> {
        let wait = Wait::new(scheduler, id, condition, timeout)?;
        Ok(Self::from_wait(wait))
    }

    pub(super) fn from_wait(wait: Wait) -> Self {
        let next = wait.deadline();
        Self {
            wait,
            key: None,
            next,
        }
    }

    pub fn session_id(&self) -> SessionId {
        self.wait.session_id()
    }
    pub fn deadline(&self) -> Instant {
        self.wait.deadline()
    }
    pub fn cancellation_handle(&self) -> Cancel {
        self.wait.cancellation_handle()
    }

    pub fn poll_updates(
        &mut self,
        scheduler: &Scheduler,
        updates: &[SessionUpdate],
    ) -> Result<Poll, Error> {
        self.wait.check_status(Instant::now())?;
        check_updates(self.session_id(), updates)?;
        self.poll(scheduler)
    }
    pub(super) fn poll_due(&self, scheduler: &Scheduler, now: Instant) -> Result<bool, Error> {
        self.wait.check_status(now)?;
        let session = scheduler
            .session(self.session_id())
            .ok_or(Error::MissingSession(self.session_id()))?;
        Ok(self.evaluation_due(EvaluationKey::capture(session), now))
    }

    fn evaluation_due(&self, key: EvaluationKey, now: Instant) -> bool {
        self.key != Some(key) || now >= self.next
    }

    pub fn poll(&mut self, scheduler: &Scheduler) -> Result<Poll, Error> {
        let now = Instant::now();
        self.wait.check_status(now)?;
        let session = scheduler
            .session(self.session_id())
            .ok_or(Error::MissingSession(self.session_id()))?;
        let key = EvaluationKey::capture(session);
        if !self.evaluation_due(key, now) {
            return Ok(Poll::Pending {
                deadline: self.next,
            });
        }
        let result = self.wait.poll_at(scheduler, now)?;
        self.key = Some(key);
        self.next = match &result {
            Poll::Pending { deadline } => *deadline,
            Poll::Matched(_) => {
                self.wait.condition.advance_cursors(session)?;
                self.wait.deadline()
            }
        };
        Ok(result)
    }
}

impl Condition {
    fn advance_cursors(&mut self, session: &Session) -> Result<(), Error> {
        match self {
            Self::All(conditions) | Self::Any(conditions) => {
                for condition in conditions {
                    condition.advance_cursors(session)?;
                }
            }
            Self::Not(condition) | Self::Fresh { condition, .. } => {
                condition.advance_cursors(session)?
            }
            Self::SignalAfter { after_revision, .. }
            | Self::CommandCompleted { after_revision, .. } => {
                *after_revision = session.activity_revisions().1
            }
            Self::EventAfter { cursor, .. } => {
                *cursor = session
                    .events(*cursor)
                    .map_err(Error::Session)?
                    .next_sequence
            }
            _ => {}
        }
        Ok(())
    }
}
