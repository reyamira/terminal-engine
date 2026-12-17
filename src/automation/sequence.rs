use super::driver::{check_updates, run_driver};
use super::subscription::EvaluationKey;
use super::{Cancel, Condition, ConditionPoll, Error, Observation, Poll, RevisionGuard, Wait};
use crate::{InputReceipt, KeyInput, MouseInput, Scheduler, SessionId, SessionUpdate};
use std::{
    collections::VecDeque,
    num::NonZeroUsize,
    time::{Duration, Instant},
};

/// Maximum work in one sequence poll. Raw input can span multiple polls.
/// Encoded keyboard and mouse actions are atomic and must fit `bytes`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SequenceBudget {
    pub actions: NonZeroUsize,
    pub bytes: NonZeroUsize,
}

impl Default for SequenceBudget {
    fn default() -> Self {
        Self {
            actions: NonZeroUsize::new(32).unwrap(),
            bytes: NonZeroUsize::new(16 * 1024).unwrap(),
        }
    }
}

enum Input {
    Bytes {
        bytes: Vec<u8>,
        offset: usize,
        interval: Duration,
        due: Option<Instant>,
    },
    Keyboard(Option<KeyInput>),
    Mouse(Option<MouseInput>),
}

enum Step {
    Expect(Condition),
    Input {
        input: Input,
        capture_text: bool,
    },
    Delay {
        duration: Duration,
        due: Option<Instant>,
    },
}

/// An ordered input/expect program with one deadline and cancellation handle.
///
/// Service output before each poll. After a budget yield, service output again
/// and resume immediately; a past `Pending` deadline is a continuation, not a timer.
/// Other pending steps resume on notifications or their returned deadline.
/// Each submitted chunk executes at most once, even after partial write failure.
///
/// Expectations use `Wait::after_input` freshness rules from the latest input
/// chunk. Delays and pacing never reset the total timeout.
/// Input waits for received output to be applied before taking its baseline.
/// This deferral uses scheduler notifications and preserves the total deadline.
pub struct Sequence {
    wait: Wait,
    steps: VecDeque<Step>,
    expecting: bool,
    failure: Option<Error>,
    budget: SequenceBudget,
    expectation_key: Option<(EvaluationKey, Instant)>,
    guard: Option<RevisionGuard>,
    input_receipts: Vec<InputReceipt>,
}

impl Sequence {
    /// Start the total timeout now, including time spent before the first poll.
    pub fn new(
        scheduler: &Scheduler,
        id: SessionId,
        timeout: Duration,
    ) -> crate::Result<Self, Error> {
        Ok(Self {
            wait: Wait::new(scheduler, id, Condition::Idle(Duration::ZERO), timeout)?,
            steps: VecDeque::new(),
            expecting: false,
            failure: None,
            budget: SequenceBudget::default(),
            expectation_key: None,
            guard: None,
            input_receipts: Vec::new(),
        })
    }

    /// Set nonzero action and submitted-byte limits for each poll.
    pub fn with_budget(mut self, budget: SequenceBudget) -> Self {
        self.budget = budget;
        self
    }

    /// Check these revisions just before the first input action executes.
    /// Deferral, expectations, delays, and budget yields do not consume the guard.
    pub fn with_guard(mut self, guard: RevisionGuard) -> Self {
        self.guard = Some(guard);
        self
    }

    /// Every admitted owned-transport input chunk, including those before failure.
    /// Receipts prove admission, not child processing; attached input has none.
    pub fn input_receipts(&self) -> &[InputReceipt] {
        &self.input_receipts
    }

    /// Append an expectation. No input or scheduler service occurs here.
    pub fn expect(mut self, condition: Condition) -> Self {
        if condition.needs_text()
            && let Some(Step::Input { capture_text, .. }) = self
                .steps
                .iter_mut()
                .rev()
                .find(|step| matches!(step, Step::Input { .. }))
        {
            *capture_text = true;
        }
        self.steps.push_back(Step::Expect(condition));
        self
    }

    fn input(mut self, input: Input) -> Self {
        self.steps.push_back(Step::Input {
            input,
            capture_text: false,
        });
        self
    }

    /// Append literal bytes, without newline or shell escaping.
    /// Large inputs split at byte boundaries to preserve the poll budget.
    pub fn send(self, bytes: impl Into<Vec<u8>>) -> Self {
        self.send_paced(bytes, Duration::ZERO)
    }

    /// Send one literal byte at a time, with this minimum interval between bytes.
    /// A zero interval uses normal bounded bulk input.
    pub fn send_paced(self, bytes: impl Into<Vec<u8>>, interval: Duration) -> Self {
        self.input(Input::Bytes {
            bytes: bytes.into(),
            offset: 0,
            interval,
            due: None,
        })
    }

    /// Encode a keyboard action against terminal modes at execution time.
    pub fn keyboard(self, input: KeyInput) -> Self {
        self.input(Input::Keyboard(Some(input)))
    }

    /// Encode a mouse action against terminal modes at execution time.
    pub fn mouse(self, input: MouseInput) -> Self {
        self.input(Input::Mouse(Some(input)))
    }

    /// Wait from the time this step starts, without blocking output service.
    pub fn delay(mut self, duration: Duration) -> Self {
        self.steps.push_back(Step::Delay {
            duration,
            due: None,
        });
        self
    }

    pub fn cancellation_handle(&self) -> Cancel {
        self.wait.cancellation_handle()
    }

    /// The total timeout, never extended by a completed action.
    pub fn deadline(&self) -> Instant {
        self.wait.deadline()
    }

    /// Advance bounded ready work without servicing output or waiting.
    /// Returns `Matched` only after every step completes, with a final snapshot.
    pub fn poll(&mut self, scheduler: &mut Scheduler) -> crate::Result<Poll, Error> {
        self.poll_with_clock(scheduler, Instant::now)
    }

    fn poll_with_clock(
        &mut self,
        scheduler: &mut Scheduler,
        now: impl FnMut() -> Instant,
    ) -> crate::Result<Poll, Error> {
        if let Some(error) = &self.failure {
            return Err(error.clone());
        }
        let result = self.advance(scheduler, now);
        if let Err(error) = &result {
            self.failure = Some(error.clone());
        }
        result
    }

    /// Advance after the external owner services sessions and applies requests.
    /// Keep processing all updates in the owner; this method consumes none.
    pub fn poll_updates(
        &mut self,
        scheduler: &mut Scheduler,
        updates: &[SessionUpdate],
    ) -> crate::Result<Poll, Error> {
        if let Some(error) = &self.failure {
            return Err(error.clone());
        }
        let status = self
            .wait
            .check_status(Instant::now())
            .and_then(|()| check_updates(self.wait.id, updates));
        if let Err(error) = status {
            self.failure = Some(error.clone());
            return Err(error);
        }
        self.poll(scheduler)
    }

    fn advance(
        &mut self,
        scheduler: &mut Scheduler,
        mut clock: impl FnMut() -> Instant,
    ) -> crate::Result<Poll, Error> {
        let mut actions = 0;
        let mut bytes_sent = 0;
        loop {
            let now = clock();
            self.wait.check_status(now)?;
            if scheduler.session(self.wait.id).is_none() {
                return Err(Error::MissingSession(self.wait.id));
            }
            if !self.expecting && self.steps.is_empty() {
                return self.wait.observation(scheduler, None).map(Poll::Matched);
            }
            if actions == self.budget.actions.get() || bytes_sent == self.budget.bytes.get() {
                return Ok(Poll::Pending { deadline: now });
            }
            if self.expecting {
                let key = EvaluationKey::capture(scheduler.session(self.wait.id).unwrap());
                if let Some((previous, deadline)) = self.expectation_key
                    && previous == key
                    && now < deadline
                {
                    return Ok(Poll::Pending { deadline });
                }
                match self.wait.evaluate_at(scheduler, now)? {
                    ConditionPoll::Pending { deadline } => {
                        self.expectation_key = Some((key, deadline));
                        return Ok(Poll::Pending { deadline });
                    }
                    ConditionPoll::Matched { visible_text } => {
                        self.expecting = false;
                        self.expectation_key = None;
                        actions += 1;
                        if self.steps.is_empty() {
                            return self
                                .wait
                                .observation(scheduler, visible_text)
                                .map(Poll::Matched);
                        }
                        continue;
                    }
                }
            }
            let mut complete = true;
            match self.steps.front_mut().unwrap() {
                Step::Expect(condition) => {
                    if let Some(input) = &self.wait.input {
                        condition.rebase_frame_revision(input.revision);
                    }
                    // Move the condition without cloning a potentially large needle.
                    let Step::Expect(condition) = self.steps.pop_front().unwrap() else {
                        unreachable!()
                    };
                    self.wait.condition = condition;
                    self.expecting = true;
                    self.expectation_key = None;
                    continue;
                }
                Step::Delay { duration, due } => {
                    let due = *due.get_or_insert_with(|| {
                        now.checked_add(*duration).unwrap_or(self.wait.deadline)
                    });
                    if now < due {
                        return Ok(Poll::Pending {
                            deadline: due.min(self.wait.deadline),
                        });
                    }
                }
                Step::Input {
                    input,
                    capture_text,
                } => {
                    let available = self.budget.bytes.get() - bytes_sent;
                    match input {
                        Input::Bytes {
                            bytes,
                            offset,
                            interval,
                            due,
                        } => {
                            if let Some(due) = *due
                                && now < due
                            {
                                return Ok(Poll::Pending {
                                    deadline: due.min(self.wait.deadline),
                                });
                            }
                            let remaining = bytes.len() - *offset;
                            let count =
                                remaining.min(if interval.is_zero() { available } else { 1 });
                            if count != 0 {
                                if !self.wait.submit_guarded_input(
                                    scheduler,
                                    *capture_text,
                                    &mut self.guard,
                                    |session| {
                                        if let Some(receipt) = session
                                            .send_tracked(&bytes[*offset..*offset + count])?
                                        {
                                            self.input_receipts.push(receipt);
                                        }
                                        Ok(())
                                    },
                                )? {
                                    return Ok(Poll::Pending {
                                        deadline: self.wait.deadline,
                                    });
                                }
                                *offset += count;
                                bytes_sent += count;
                            }
                            complete = *offset == bytes.len();
                            if !complete && !interval.is_zero() {
                                *due = Some(
                                    clock().checked_add(*interval).unwrap_or(self.wait.deadline),
                                );
                            }
                        }
                        Input::Keyboard(input) => {
                            // An atomic action gets the full byte allowance. A rejected
                            // oversized event is terminal, never retried or partly sent.
                            if bytes_sent != 0 {
                                return Ok(Poll::Pending { deadline: now });
                            }
                            let mut submitted = None;
                            if !self.wait.submit_guarded_input(
                                scheduler,
                                *capture_text,
                                &mut self.guard,
                                |session| {
                                    let mut receipt = None;
                                    let result = session.keyboard_tracked_with_budget(
                                        input.take().unwrap(),
                                        available,
                                        &mut receipt,
                                    );
                                    if let Some(receipt) = receipt {
                                        self.input_receipts.push(receipt);
                                    }
                                    submitted = result?;
                                    Ok(())
                                },
                            )? {
                                return Ok(Poll::Pending {
                                    deadline: self.wait.deadline,
                                });
                            }
                            bytes_sent +=
                                submitted.ok_or(Error::InputExceedsBudget { limit: available })?;
                        }
                        Input::Mouse(input) => {
                            if bytes_sent != 0 {
                                return Ok(Poll::Pending { deadline: now });
                            }
                            let mut submitted = None;
                            if !self.wait.submit_guarded_input(
                                scheduler,
                                *capture_text,
                                &mut self.guard,
                                |session| {
                                    let mut receipt = None;
                                    let result = session.mouse_tracked_with_budget(
                                        input.take().unwrap(),
                                        available,
                                        &mut receipt,
                                    );
                                    if let Some(receipt) = receipt {
                                        self.input_receipts.push(receipt);
                                    }
                                    submitted = result?;
                                    Ok(())
                                },
                            )? {
                                return Ok(Poll::Pending {
                                    deadline: self.wait.deadline,
                                });
                            }
                            bytes_sent +=
                                submitted.ok_or(Error::InputExceedsBudget { limit: available })?;
                        }
                    }
                }
            }
            actions += 1;
            if complete {
                self.steps.pop_front();
            }
        }
    }

    /// Drive all sessions and deliver every service batch to the host callback.
    /// The callback must not block and must drain host requests on every wake.
    pub fn run(
        &mut self,
        scheduler: &mut Scheduler,
        drive: impl FnMut(&mut Scheduler, &[SessionUpdate]) -> crate::Result<()>,
    ) -> crate::Result<Observation, Error> {
        if let Some(error) = &self.failure {
            return Err(error.clone());
        }
        let cancel = self.cancellation_handle();
        let result = run_driver(
            scheduler,
            self.deadline(),
            &cancel,
            drive,
            |scheduler, updates| self.poll_updates(scheduler, updates),
        );
        if let Err(error) = &result {
            self.failure = Some(error.clone());
        }
        result
    }
}

#[cfg(test)]
mod tests;
