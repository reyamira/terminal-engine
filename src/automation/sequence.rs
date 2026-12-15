use super::{
    AutomationCancel, AutomationCondition, AutomationError, AutomationObservation, AutomationPoll,
    AutomationWait, ConditionPoll, check_updates, run_driver,
};
use crate::{Scheduler, SessionId, SessionUpdate};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

enum Step {
    Expect(AutomationCondition),
    Send(Vec<u8>),
}

/// An ordered expect/send program with one deadline and cancellation handle.
///
/// Build with `expect` and `send`. Use `run` for a blocking scheduler driver, or
/// service sessions and call `poll_updates` from the existing owner loop.
/// `Pending` supplies the next idle or timeout deadline; it is not a poll interval.
/// Stop driving after `Matched` or an error. Each send executes at most once,
/// including when a transport reports failure after delivering a prefix.
///
/// Expectations after a send use the same freshness rules as
/// `AutomationWait::after_input`, until the next send establishes a new boundary.
pub struct AutomationSequence {
    wait: AutomationWait,
    steps: VecDeque<Step>,
    expecting: bool,
    failure: Option<AutomationError>,
}

impl AutomationSequence {
    /// Start the total timeout now, including time spent before the first poll.
    pub fn new(
        scheduler: &Scheduler,
        id: SessionId,
        timeout: Duration,
    ) -> Result<Self, AutomationError> {
        Ok(Self {
            wait: AutomationWait::new(
                scheduler,
                id,
                AutomationCondition::Idle(Duration::ZERO),
                timeout,
            )?,
            steps: VecDeque::new(),
            expecting: false,
            failure: None,
        })
    }

    /// Append an expectation. No input or scheduler service occurs here.
    pub fn expect(mut self, condition: AutomationCondition) -> Self {
        self.steps.push_back(Step::Expect(condition));
        self
    }

    /// Append literal input bytes. This does not add a newline or shell escaping.
    pub fn send(mut self, bytes: impl Into<Vec<u8>>) -> Self {
        self.steps.push_back(Step::Send(bytes.into()));
        self
    }

    pub fn cancellation_handle(&self) -> AutomationCancel {
        self.wait.cancellation_handle()
    }

    /// The total timeout, never extended by a matched expectation or sent input.
    pub fn deadline(&self) -> Instant {
        self.wait.deadline()
    }

    /// Advance ready steps without servicing output or waiting.
    /// Returns `Matched` only after every step completes, with a final snapshot.
    pub fn poll(&mut self, scheduler: &mut Scheduler) -> Result<AutomationPoll, AutomationError> {
        if let Some(error) = &self.failure {
            return Err(error.clone());
        }
        let result = self.advance(scheduler);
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
    ) -> Result<AutomationPoll, AutomationError> {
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

    fn advance(&mut self, scheduler: &mut Scheduler) -> Result<AutomationPoll, AutomationError> {
        loop {
            self.wait.check_status(Instant::now())?;
            if self.expecting {
                match self.wait.evaluate_at(scheduler, Instant::now())? {
                    ConditionPoll::Pending { deadline } => {
                        return Ok(AutomationPoll::Pending { deadline });
                    }
                    ConditionPoll::Matched { visible_text } => {
                        self.expecting = false;
                        if self.steps.is_empty() {
                            return self
                                .wait
                                .observation(scheduler, visible_text)
                                .map(AutomationPoll::Matched);
                        }
                    }
                }
            }
            match self.steps.pop_front() {
                Some(Step::Expect(mut condition)) => {
                    if let AutomationCondition::RevisionChanged(after) = &mut condition
                        && let Some(input) = &self.wait.input
                    {
                        *after = input.revision;
                    }
                    self.wait.condition = condition;
                    self.expecting = true;
                }
                Some(Step::Send(bytes)) => {
                    let capture_text = self.steps.iter().any(|step| {
                        matches!(step, Step::Expect(AutomationCondition::VisibleText(_)))
                    });
                    self.wait
                        .submit_input(scheduler, capture_text, |session| session.send(&bytes))?;
                }
                None => {
                    let session = scheduler
                        .session(self.wait.id)
                        .ok_or(AutomationError::MissingSession(self.wait.id))?;
                    return AutomationObservation::capture(session).map(AutomationPoll::Matched);
                }
            }
        }
    }

    /// Drive all sessions and deliver every service batch to the host callback.
    /// The callback must not block and must drain host requests on every wake.
    pub fn run(
        &mut self,
        scheduler: &mut Scheduler,
        drive: impl FnMut(&mut Scheduler, &[SessionUpdate]) -> crate::Result<()>,
    ) -> Result<AutomationObservation, AutomationError> {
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
mod tests {
    use super::*;
    use crate::{HostTransport, PtySize, Session, SessionOptions};
    use std::{
        io::{self, Write},
        sync::{Arc, Mutex},
    };

    struct Host(Arc<Mutex<Vec<u8>>>, bool);

    impl Write for Host {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if self.1 {
                return Err(io::Error::other("write failed"));
            }
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl HostTransport for Host {
        fn resize(&mut self, _: PtySize) -> io::Result<()> {
            Ok(())
        }
    }

    fn attached(scheduler: &mut Scheduler, fail: bool) -> (SessionId, Arc<Mutex<Vec<u8>>>) {
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let session =
            Session::attach(SessionOptions::default(), Host(bytes.clone(), fail)).unwrap();
        (scheduler.insert(session).unwrap(), bytes)
    }

    fn feed(scheduler: &mut Scheduler, id: SessionId, bytes: &[u8]) {
        scheduler
            .with_session(id, |session| session.feed(bytes))
            .unwrap()
            .1
            .unwrap();
    }

    #[test]
    fn external_owner_runs_expect_send_expect_without_duplicate_sends() {
        let mut scheduler = Scheduler::default();
        let (id, sent) = attached(&mut scheduler, false);
        let mut sequence = AutomationSequence::new(&scheduler, id, Duration::from_secs(1))
            .unwrap()
            .expect(AutomationCondition::VisibleText("ready".into()))
            .send(b"first\r".to_vec())
            .expect(AutomationCondition::VisibleText("ready".into()))
            .send(b"second\r".to_vec())
            .expect(AutomationCondition::VisibleText("done".into()));
        let deadline = sequence.deadline();
        assert!(matches!(
            sequence.poll(&mut scheduler),
            Ok(AutomationPoll::Pending { .. })
        ));
        assert!(sent.lock().unwrap().is_empty());
        feed(&mut scheduler, id, b"ready");
        let updates = scheduler.service();
        assert!(matches!(
            sequence.poll_updates(&mut scheduler, &updates),
            Ok(AutomationPoll::Pending { .. })
        ));
        assert_eq!(*sent.lock().unwrap(), b"first\r");
        feed(&mut scheduler, id, b"\r\nlog");
        assert!(matches!(
            sequence.poll(&mut scheduler),
            Ok(AutomationPoll::Pending { .. })
        ));
        assert_eq!(*sent.lock().unwrap(), b"first\r");
        feed(&mut scheduler, id, b"\r\nready");
        assert!(matches!(
            sequence.poll(&mut scheduler),
            Ok(AutomationPoll::Pending { .. })
        ));
        assert_eq!(*sent.lock().unwrap(), b"first\rsecond\r");
        feed(&mut scheduler, id, b"\r\ndone");
        let AutomationPoll::Matched(observation) = sequence.poll(&mut scheduler).unwrap() else {
            panic!("sequence did not complete");
        };
        assert!(observation.visible_text.contains("done"));
        assert_eq!(sequence.deadline(), deadline);
    }

    #[test]
    fn cancellation_timeout_and_failed_send_stop_later_side_effects() {
        let mut scheduler = Scheduler::default();
        let (id, sent) = attached(&mut scheduler, false);
        let mut cancelled = AutomationSequence::new(&scheduler, id, Duration::from_secs(1))
            .unwrap()
            .send(b"never".to_vec());
        cancelled.cancellation_handle().cancel();
        assert!(matches!(
            cancelled.poll(&mut scheduler),
            Err(AutomationError::Cancelled)
        ));
        assert!(sent.lock().unwrap().is_empty());
        let mut expired = AutomationSequence::new(&scheduler, id, Duration::ZERO)
            .unwrap()
            .send(b"never".to_vec());
        assert!(matches!(
            expired.poll(&mut scheduler),
            Err(AutomationError::TimedOut)
        ));
        assert!(sent.lock().unwrap().is_empty());
        let (failed, _) = attached(&mut scheduler, true);
        let mut sequence = AutomationSequence::new(&scheduler, failed, Duration::from_secs(1))
            .unwrap()
            .send(b"fail".to_vec())
            .send(b"later".to_vec());
        assert!(matches!(
            sequence.poll(&mut scheduler),
            Err(AutomationError::Session(_))
        ));
        scheduler.remove(failed);
        assert!(matches!(
            sequence.poll(&mut scheduler),
            Err(AutomationError::Session(_))
        ));
    }

    #[test]
    fn external_service_errors_prevent_sends() {
        let mut scheduler = Scheduler::default();
        let (id, sent) = attached(&mut scheduler, false);
        let mut sequence = AutomationSequence::new(&scheduler, id, Duration::from_secs(1))
            .unwrap()
            .send(b"never".to_vec());
        let updates = [SessionUpdate {
            id,
            revision: 0,
            changed: false,
            bytes_consumed: 0,
            alive: true,
            output_drained: true,
            error: Some("parser failed".into()),
        }];
        assert!(
            matches!(sequence.poll_updates(&mut scheduler, &updates), Err(AutomationError::Session(error)) if error == "parser failed")
        );
        assert!(sent.lock().unwrap().is_empty());
    }

    #[test]
    fn blocking_driver_handles_host_responses_and_cancel_wakes() {
        let mut scheduler = Scheduler::default();
        let (id, sent) = attached(&mut scheduler, false);
        let mut sequence = AutomationSequence::new(&scheduler, id, Duration::from_secs(1))
            .unwrap()
            .expect(AutomationCondition::VisibleText("ready".into()))
            .send(b"answer\r".to_vec())
            .expect(AutomationCondition::VisibleText("reply".into()));
        let wake = scheduler.wake_handle();
        let (publish, receive) = std::sync::mpsc::channel();
        let (input_ready, wait_input) = std::sync::mpsc::channel();
        let producer = std::thread::spawn(move || {
            publish.send(b"ready".as_slice()).unwrap();
            wake.wake();
            wait_input.recv().unwrap();
            publish.send(b"\r\nreply".as_slice()).unwrap();
            wake.wake();
        });
        let mut signal = Some(input_ready);
        sequence
            .run(&mut scheduler, |scheduler, _| {
                for bytes in receive.try_iter() {
                    scheduler
                        .with_session(id, |session| session.feed(bytes))
                        .unwrap()
                        .1?;
                }
                if !sent.lock().unwrap().is_empty()
                    && let Some(signal) = signal.take()
                {
                    signal.send(()).unwrap();
                }
                Ok(())
            })
            .unwrap();
        producer.join().unwrap();

        let mut sequence = AutomationSequence::new(&scheduler, id, Duration::from_secs(1))
            .unwrap()
            .expect(AutomationCondition::VisibleText("never".into()))
            .send(b"never".to_vec());
        let cancel = sequence.cancellation_handle();
        let (signal, gate) = std::sync::mpsc::channel();
        let producer = std::thread::spawn(move || {
            gate.recv().unwrap();
            cancel.cancel();
        });
        let mut signal = Some(signal);
        assert!(matches!(
            sequence.run(&mut scheduler, |_, _| {
                if let Some(signal) = signal.take() {
                    signal.send(()).unwrap();
                }
                Ok(())
            }),
            Err(AutomationError::Cancelled)
        ));
        producer.join().unwrap();
        assert_eq!(*sent.lock().unwrap(), b"answer\r");
    }
}
