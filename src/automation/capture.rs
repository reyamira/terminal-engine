use super::subscription::EvaluationKey;
use super::{
    Cancel, Condition, ConditionPoll, Error, Observation, RevisionGuard, Wait,
    driver::check_updates,
};
use crate::{
    InputDelivery, InputDeliveryState, InputReceipt, OutputBarrier, Scheduler, SessionId,
    SessionUpdate,
};
use std::time::Duration;
use web_time::Instant;

/// Native hold metadata, independent of renderer presentation policy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SynchronizationState {
    pub active: bool,
    pub epoch: u64,
    pub started: Option<Instant>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SynchronizationRelease {
    NotHeld,
    Released,
    Pending,
    /// The capture fail-safe elapsed; the native hold can still be active.
    TimedOut,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureStatus {
    Matched,
    TimedOut,
    Cancelled,
    InputClosed,
}

#[derive(Clone, Debug)]
pub struct CaptureEvidence {
    pub revisions: RevisionGuard,
    pub condition_matched: Option<bool>,
    /// Covers bytes already received when the barrier was taken, never future output.
    pub output_barrier_reached: bool,
    pub input_delivery: Option<InputDelivery>,
    pub synchronization: SynchronizationState,
    pub release: SynchronizationRelease,
}

#[derive(Clone, Debug)]
pub struct CaptureOutcome {
    pub status: CaptureStatus,
    pub observation: Observation,
    pub evidence: CaptureEvidence,
}

#[derive(Debug)]
pub enum CapturePoll {
    Pending { deadline: Instant },
    Complete(CaptureOutcome),
}

/// Capture a condition together with input delivery, parser drain and hold evidence.
/// Release timeout is separate from the total wait timeout. It never resets or
/// changes the application's synchronized-output mode. No response causality is inferred.
/// A completed capture cannot be polled again.
pub struct Capture {
    wait: Wait,
    barrier: OutputBarrier,
    receipt: Option<InputReceipt>,
    release_timeout: Duration,
    hold: Option<(u64, Instant)>,
    initial_epoch: u64,
    completed: bool,
    evaluation: Option<Evaluation>,
}

struct Evaluation {
    key: EvaluationKey,
    matched: bool,
    deadline: Instant,
    visible_text: Option<String>,
}

impl Capture {
    pub fn new(
        scheduler: &Scheduler,
        id: SessionId,
        condition: Condition,
        timeout: Duration,
    ) -> Result<Self, Error> {
        let wait = Wait::new(scheduler, id, condition, timeout)?;
        Self::from_wait(scheduler, wait, None)
    }

    /// Submit literal input exactly once, with the same freshness rules as `Wait`.
    /// Delivery receipts require an owned PTY transport.
    /// Returns `PendingOutput` without sending if pre-input output needs service.
    pub fn after_input(
        scheduler: &mut Scheduler,
        id: SessionId,
        condition: Condition,
        timeout: Duration,
        bytes: &[u8],
    ) -> Result<Self, Error> {
        let mut receipt = None;
        let wait = Wait::after_input(scheduler, id, condition, timeout, |session| {
            receipt = Some(session.send_with_receipt(bytes)?);
            Ok(())
        })?;
        Self::from_wait(scheduler, wait, receipt)
    }

    fn from_wait(
        scheduler: &Scheduler,
        wait: Wait,
        receipt: Option<InputReceipt>,
    ) -> Result<Self, Error> {
        let session = scheduler
            .session(wait.id)
            .ok_or(Error::MissingSession(wait.id))?;
        let synchronization = session.synchronized_output().map_err(Error::Session)?;
        Ok(Self {
            wait,
            barrier: session.capture_output_barrier(),
            receipt,
            release_timeout: Duration::from_secs(1),
            hold: synchronization.active.then(|| {
                (
                    synchronization.epoch,
                    synchronization.started.unwrap_or_else(Instant::now),
                )
            }),
            initial_epoch: synchronization.epoch,
            completed: false,
            evaluation: None,
        })
    }

    /// Bound only synchronized-output release, without extending the total timeout.
    pub fn with_synchronization_timeout(mut self, timeout: Duration) -> Self {
        self.release_timeout = timeout;
        self
    }

    pub fn session_id(&self) -> SessionId {
        self.wait.id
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
    ) -> Result<CapturePoll, Error> {
        check_updates(self.wait.id, updates)?;
        self.poll(scheduler)
    }

    pub fn poll(&mut self, scheduler: &Scheduler) -> Result<CapturePoll, Error> {
        if self.completed {
            return Err(Error::AlreadyCompleted);
        }
        let now = Instant::now();
        let session = scheduler
            .session(self.wait.id)
            .ok_or(Error::MissingSession(self.wait.id))?;
        let synchronization = session.synchronized_output().map_err(Error::Session)?;
        let mut deadline = self.wait.deadline();
        let release = if synchronization.active {
            if self
                .hold
                .is_none_or(|(epoch, _)| epoch != synchronization.epoch)
            {
                self.hold = Some((
                    synchronization.epoch,
                    synchronization.started.unwrap_or(now),
                ));
            }
            let started = self.hold.unwrap().1;
            match started.checked_add(self.release_timeout) {
                Some(due) if now >= due => SynchronizationRelease::TimedOut,
                Some(due) => {
                    deadline = deadline.min(due);
                    SynchronizationRelease::Pending
                }
                None => SynchronizationRelease::Pending,
            }
        } else if self.hold.is_some() || synchronization.epoch != self.initial_epoch {
            SynchronizationRelease::Released
        } else {
            SynchronizationRelease::NotHeld
        };
        let input_delivery = self
            .receipt
            .map(|receipt| session.input_delivery(receipt))
            .transpose()
            .map_err(Error::Session)?;
        let output_barrier_reached = session
            .output_barrier_reached(self.barrier)
            .map_err(Error::Session)?;
        let key = EvaluationKey::capture(session);
        let mut stopped = match self.wait.check_status(now) {
            Ok(()) => None,
            Err(Error::TimedOut) => Some(CaptureStatus::TimedOut),
            Err(Error::Cancelled) => Some(CaptureStatus::Cancelled),
            Err(error) => return Err(error),
        };
        if stopped.is_none()
            && !self
                .evaluation
                .as_ref()
                .is_some_and(|evaluation| evaluation.key == key && now < evaluation.deadline)
        {
            match self.wait.evaluate_at(scheduler, now) {
                Ok(ConditionPoll::Matched { visible_text }) => {
                    self.evaluation = Some(Evaluation {
                        key,
                        matched: true,
                        deadline: self.wait.deadline(),
                        visible_text,
                    })
                }
                Ok(ConditionPoll::Pending { deadline }) => {
                    self.evaluation = Some(Evaluation {
                        key,
                        matched: false,
                        deadline,
                        visible_text: None,
                    })
                }
                Err(Error::TimedOut) => stopped = Some(CaptureStatus::TimedOut),
                Err(Error::Cancelled) => stopped = Some(CaptureStatus::Cancelled),
                Err(error) => return Err(error),
            }
        }
        let evaluated = self
            .evaluation
            .as_ref()
            .filter(|evaluation| evaluation.key == key);
        let condition_matched = evaluated.map(|evaluation| evaluation.matched);
        if let Some(evaluation) = evaluated {
            deadline = deadline.min(evaluation.deadline);
        }
        let input_closed = input_delivery
            .as_ref()
            .is_some_and(|delivery| delivery.state == InputDeliveryState::Closed);
        let delivered = input_delivery
            .as_ref()
            .is_none_or(|delivery| delivery.state == InputDeliveryState::Delivered);
        let status = stopped
            .or_else(|| input_closed.then_some(CaptureStatus::InputClosed))
            .or_else(|| {
                (condition_matched == Some(true)
                    && delivered
                    && output_barrier_reached
                    && release != SynchronizationRelease::Pending)
                    .then_some(CaptureStatus::Matched)
            });
        let Some(status) = status else {
            return Ok(CapturePoll::Pending { deadline });
        };
        // Diagnostics remain available even when the total wait expired or input closed.
        let visible_text = self
            .evaluation
            .as_mut()
            .filter(|evaluation| evaluation.key == key)
            .and_then(|evaluation| evaluation.visible_text.take());
        let observation = match visible_text {
            Some(text) => Observation::with_text(session, text)?,
            None => Observation::capture(session)?,
        };
        let status = match self.wait.check_status(Instant::now()) {
            Ok(()) => status,
            Err(Error::TimedOut) => CaptureStatus::TimedOut,
            Err(Error::Cancelled) => CaptureStatus::Cancelled,
            Err(error) => return Err(error),
        };
        let outcome = CaptureOutcome {
            status,
            observation,
            evidence: CaptureEvidence {
                revisions: RevisionGuard::capture(session),
                condition_matched,
                output_barrier_reached,
                input_delivery,
                synchronization,
                release,
            },
        };
        self.completed = true;
        Ok(CapturePoll::Complete(outcome))
    }

    /// Service through the same host callback contract as `Wait::run`.
    /// Completion includes diagnostic evidence, even after cancellation or timeout.
    pub fn run(
        &mut self,
        scheduler: &mut Scheduler,
        mut drive: impl FnMut(&mut Scheduler, &[SessionUpdate]) -> crate::Result<()>,
    ) -> Result<CaptureOutcome, Error> {
        loop {
            let updates = scheduler.service();
            drive(scheduler, &updates).map_err(Error::Driver)?;
            match self.poll_updates(scheduler, &updates)? {
                CapturePoll::Complete(outcome) => return Ok(outcome),
                CapturePoll::Pending { deadline } => {
                    scheduler.wait_until(Some(deadline));
                }
            }
        }
    }
}
