use super::driver::{check_updates, run_driver};
use super::{
    Cancel, Condition, ConditionPoll, Error, InputBoundary, Observation, Poll, Wait, text,
};
use crate::{Scheduler, Session, SessionId, SessionMode, SessionUpdate};
use std::{
    sync::{Arc, atomic::AtomicBool},
    time::{Duration, Instant},
};

impl Wait {
    pub fn new(
        scheduler: &Scheduler,
        id: SessionId,
        condition: Condition,
        timeout: Duration,
    ) -> crate::Result<Self, Error> {
        if scheduler.session(id).is_none() {
            return Err(Error::MissingSession(id));
        }
        let started = Instant::now();
        let deadline = started
            .checked_add(timeout)
            .ok_or(Error::DeadlineOverflow)?;
        Ok(Self {
            id,
            condition,
            started,
            deadline,
            cancel: Cancel {
                cancelled: Arc::new(AtomicBool::new(false)),
                wake: scheduler.wake_handle(),
            },
            input: None,
        })
    }

    /// Submit input once through the scheduler, then wait for fresh state.
    /// The callback must not block. A failed write can have delivered a prefix;
    /// this method never retries it.
    ///
    /// Text must include a changed occurrence, not an unchanged pre-input match.
    /// Identical redraws cannot prove freshness from native viewport state.
    /// Prompt needs a new primary prompt start, not a delayed input marker.
    /// Idle starts no earlier than input. RevisionChanged excludes input changes.
    /// These boundaries establish freshness, not a causal response to the input.
    pub fn after_input(
        scheduler: &mut Scheduler,
        id: SessionId,
        condition: Condition,
        timeout: Duration,
        input: impl FnOnce(&mut Session) -> crate::Result<()>,
    ) -> crate::Result<Self, Error> {
        let mut wait = Self::new(scheduler, id, condition, timeout)?;
        let capture_text = matches!(wait.condition, Condition::VisibleText(_));
        wait.submit_input(scheduler, capture_text, input)?;
        Ok(wait)
    }

    pub(super) fn submit_input(
        &mut self,
        scheduler: &mut Scheduler,
        capture_text: bool,
        input: impl FnOnce(&mut Session) -> crate::Result<()>,
    ) -> crate::Result<(), Error> {
        self.check_status(Instant::now())?;
        let session = scheduler
            .session(self.id)
            .ok_or(Error::MissingSession(self.id))?;
        let prompt_revision = session.prompt_start_revision();
        let visible_text = capture_text
            .then(|| session.read("viewport", "plain"))
            .transpose()
            .map_err(Error::Session)?;
        self.check_status(Instant::now())?;
        let started = Instant::now();
        let (current, result) = scheduler
            .with_session(self.id, input)
            .ok_or(Error::MissingSession(self.id))?;
        result.map_err(Error::Session)?;
        if current != self.id {
            return Err(Error::MissingSession(self.id));
        }
        let revision = scheduler.session(self.id).unwrap().revision();
        self.input = Some(InputBoundary {
            started,
            prompt_revision,
            revision,
            visible_text,
        });
        if let Condition::RevisionChanged(after) = &mut self.condition {
            *after = revision;
        }
        Ok(())
    }

    pub(super) fn check_status(&self, now: Instant) -> crate::Result<(), Error> {
        if self.cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if now >= self.deadline {
            return Err(Error::TimedOut);
        }
        Ok(())
    }

    /// Evaluate after an external owner services sessions and applies requests.
    /// Target service errors are returned without hiding other sessions' updates.
    pub fn poll_updates(
        &self,
        scheduler: &Scheduler,
        updates: &[SessionUpdate],
    ) -> crate::Result<Poll, Error> {
        self.check_status(Instant::now())?;
        check_updates(self.id, updates)?;
        self.poll(scheduler)
    }

    pub fn cancellation_handle(&self) -> Cancel {
        self.cancel.clone()
    }

    pub fn deadline(&self) -> Instant {
        self.deadline
    }

    /// Evaluate without waiting, parsing pending output, or consuming updates.
    /// Service the scheduler first, then poll after host requests have been applied.
    /// Cancellation and the timeout take precedence over a matching condition.
    pub fn poll(&self, scheduler: &Scheduler) -> crate::Result<Poll, Error> {
        self.poll_at(scheduler, Instant::now())
    }

    pub(super) fn poll_at(
        &self,
        scheduler: &Scheduler,
        now: Instant,
    ) -> crate::Result<Poll, Error> {
        match self.evaluate_at(scheduler, now)? {
            ConditionPoll::Pending { deadline } => Ok(Poll::Pending { deadline }),
            ConditionPoll::Matched { visible_text } => {
                self.observation(scheduler, visible_text).map(Poll::Matched)
            }
        }
    }

    pub(super) fn observation(
        &self,
        scheduler: &Scheduler,
        visible_text: Option<String>,
    ) -> crate::Result<Observation, Error> {
        let session = scheduler
            .session(self.id)
            .ok_or(Error::MissingSession(self.id))?;
        let observation = match visible_text {
            Some(text) => Observation::with_text(session, text),
            None => Observation::capture(session)?,
        };
        self.check_status(Instant::now())?;
        Ok(observation)
    }

    pub(super) fn evaluate_at(
        &self,
        scheduler: &Scheduler,
        now: Instant,
    ) -> crate::Result<ConditionPoll, Error> {
        self.check_status(now)?;
        let session = scheduler
            .session(self.id)
            .ok_or(Error::MissingSession(self.id))?;
        let mut next = self.deadline;
        let mut visible_text = None;
        let matched = match &self.condition {
            Condition::VisibleText(needle) => {
                let fresh = self.input.as_ref().is_none_or(|input| {
                    session
                        .last_output_at()
                        .is_some_and(|last| last >= input.started)
                });
                if fresh {
                    let text = session.read("viewport", "plain").map_err(Error::Session)?;
                    let matched = match self
                        .input
                        .as_ref()
                        .and_then(|input| input.visible_text.as_deref())
                    {
                        Some(before) => text::contains_fresh(before, &text, needle, self.deadline),
                        None => text.contains(needle),
                    };
                    visible_text = Some(text);
                    matched
                } else {
                    false
                }
            }
            Condition::Idle(quiet) => {
                let mut last = session.last_output_at().unwrap_or(self.started);
                if let Some(input) = &self.input {
                    last = last.max(input.started);
                }
                if session.pending_output_bytes() != 0 {
                    false
                } else if let Some(due) = last.checked_add(*quiet) {
                    next = next.min(due);
                    now >= due
                } else {
                    // An idle duration beyond the clock range cannot be reached
                    // before this wait's already-validated timeout.
                    false
                }
            }
            Condition::Exited => {
                session.mode() != SessionMode::Replay
                    && !session.is_alive()
                    && session.output_drained()
            }
            Condition::RevisionChanged(after) => session.revision() != *after,
            Condition::Prompt => {
                let fresh = self
                    .input
                    .as_ref()
                    .is_none_or(|input| session.prompt_start_revision() != input.prompt_revision);
                fresh && session.at_prompt().map_err(Error::Session)?
            }
        };
        if matched {
            Ok(ConditionPoll::Matched { visible_text })
        } else {
            Ok(ConditionPoll::Pending { deadline: next })
        }
    }

    /// Drive the scheduler until matched, cancelled, failed, or timed out.
    /// Every service batch reaches `drive`, including unrelated sessions and errors.
    /// `drive` also runs on host-only wakes and must drain the host request channel.
    /// Host producers must publish requests before calling `SchedulerWake::wake`.
    ///
    /// The callback must not block. Use `poll` instead when the host owns its loop.
    /// No scheduler updates are silently consumed by this method.
    pub fn run(
        &self,
        scheduler: &mut Scheduler,
        drive: impl FnMut(&mut Scheduler, &[SessionUpdate]) -> crate::Result<()>,
    ) -> crate::Result<Observation, Error> {
        run_driver(
            scheduler,
            self.deadline,
            &self.cancel,
            drive,
            |scheduler, updates| self.poll_updates(scheduler, updates),
        )
    }
}
