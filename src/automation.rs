//! Event-driven waits on the scheduler's owner thread.
//!
//! `poll` only inspects current state. Hosts can keep their own event loop,
//! service sessions, and poll after each notification or returned deadline.
//! `run` supplies a blocking driver for callers that do not have an event loop.
#![forbid(unsafe_code)]

mod sequence;
mod text;

pub use sequence::AutomationSequence;

use crate::{
    Scheduler, SchedulerWake, Session, SessionId, SessionInfo, SessionMode, SessionUpdate,
    TerminalIntelligence,
};
use std::{
    fmt,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

/// Conditions inspect native VT state, not raw escape sequences or event retention.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AutomationCondition {
    /// A literal substring of the current viewport's plain text.
    VisibleText(String),
    /// No ingested output for this duration, with no output waiting for service.
    /// Resizes, input, and animation revisions do not reset this duration.
    Idle(Duration),
    /// A live transport has exited and its final output has been drained.
    /// Replay sessions never satisfy this condition.
    Exited,
    /// The current frame revision differs from this revision, including wraparound.
    RevisionChanged(u64),
    /// Ghostty reports that the terminal is at a shell prompt.
    Prompt,
}

/// A fresh snapshot captured only when a condition matches, or on explicit request.
/// Terminal text and child-reported intelligence remain untrusted data.
#[derive(Clone, Debug)]
pub struct AutomationObservation {
    pub session: SessionInfo,
    pub visible_text: String,
    pub intelligence: TerminalIntelligence,
    pub last_output_at: Option<Instant>,
    pub output_drained: bool,
}

impl AutomationObservation {
    /// Capture current state without servicing the scheduler or waiting for output.
    /// The owner must service pending output first when a drained snapshot is needed.
    pub fn capture(session: &Session) -> Result<Self, AutomationError> {
        let visible_text = session
            .read("viewport", "plain")
            .map_err(AutomationError::Session)?;
        Ok(Self::with_text(session, visible_text))
    }

    fn with_text(session: &Session, visible_text: String) -> Self {
        Self {
            session: session.info(),
            visible_text,
            intelligence: session.intelligence(),
            last_output_at: session.last_output_at(),
            output_drained: session.output_drained(),
        }
    }
}

/// A thread-safe, one-way cancellation request, tied to the owning scheduler.
#[derive(Clone)]
pub struct AutomationCancel {
    cancelled: Arc<AtomicBool>,
    wake: SchedulerWake,
}

impl AutomationCancel {
    /// Publish cancellation before waking the owner, including a cancellation
    /// that races with its transition from `poll` to `Scheduler::wait`.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        self.wake.wake();
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }
}

#[derive(Debug)]
pub enum AutomationPoll {
    /// Recheck on a scheduler notification, or at this deadline, whichever is first.
    /// This is an idle or timeout deadline, never a recurring polling interval.
    Pending {
        deadline: Instant,
    },
    Matched(AutomationObservation),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AutomationError {
    MissingSession(SessionId),
    Cancelled,
    TimedOut,
    DeadlineOverflow,
    Session(String),
    Driver(String),
}

impl fmt::Display for AutomationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingSession(id) => write!(f, "session {id} is not scheduled"),
            Self::Cancelled => f.write_str("automation wait cancelled"),
            Self::TimedOut => f.write_str("automation wait timed out"),
            Self::DeadlineOverflow => f.write_str("automation timeout exceeds the clock range"),
            Self::Session(error) => write!(f, "automation session error: {error}"),
            Self::Driver(error) => write!(f, "automation driver error: {error}"),
        }
    }
}

impl std::error::Error for AutomationError {}

struct InputBoundary {
    started: Instant,
    prompt_revision: u64,
    revision: u64,
    visible_text: Option<String>,
}

enum ConditionPoll {
    Pending { deadline: Instant },
    Matched { visible_text: Option<String> },
}

/// A bounded wait that does not own or borrow the scheduler between polls.
/// Cancellation is permanent. Drop the wait and its cancellation handles when done.
pub struct AutomationWait {
    id: SessionId,
    condition: AutomationCondition,
    started: Instant,
    deadline: Instant,
    cancel: AutomationCancel,
    input: Option<InputBoundary>,
}

impl AutomationWait {
    pub fn new(
        scheduler: &Scheduler,
        id: SessionId,
        condition: AutomationCondition,
        timeout: Duration,
    ) -> Result<Self, AutomationError> {
        if scheduler.session(id).is_none() {
            return Err(AutomationError::MissingSession(id));
        }
        let started = Instant::now();
        let deadline = started
            .checked_add(timeout)
            .ok_or(AutomationError::DeadlineOverflow)?;
        Ok(Self {
            id,
            condition,
            started,
            deadline,
            cancel: AutomationCancel {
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
        condition: AutomationCondition,
        timeout: Duration,
        input: impl FnOnce(&mut Session) -> crate::Result<()>,
    ) -> Result<Self, AutomationError> {
        let mut wait = Self::new(scheduler, id, condition, timeout)?;
        let capture_text = matches!(wait.condition, AutomationCondition::VisibleText(_));
        wait.submit_input(scheduler, capture_text, input)?;
        Ok(wait)
    }

    fn submit_input(
        &mut self,
        scheduler: &mut Scheduler,
        capture_text: bool,
        input: impl FnOnce(&mut Session) -> crate::Result<()>,
    ) -> Result<(), AutomationError> {
        self.check_status(Instant::now())?;
        let session = scheduler
            .session(self.id)
            .ok_or(AutomationError::MissingSession(self.id))?;
        let prompt_revision = session.prompt_start_revision();
        let visible_text = capture_text
            .then(|| session.read("viewport", "plain"))
            .transpose()
            .map_err(AutomationError::Session)?;
        self.check_status(Instant::now())?;
        let started = Instant::now();
        let (current, result) = scheduler
            .with_session(self.id, input)
            .ok_or(AutomationError::MissingSession(self.id))?;
        result.map_err(AutomationError::Session)?;
        if current != self.id {
            return Err(AutomationError::MissingSession(self.id));
        }
        let revision = scheduler.session(self.id).unwrap().revision();
        self.input = Some(InputBoundary {
            started,
            prompt_revision,
            revision,
            visible_text,
        });
        if let AutomationCondition::RevisionChanged(after) = &mut self.condition {
            *after = revision;
        }
        Ok(())
    }

    fn check_status(&self, now: Instant) -> Result<(), AutomationError> {
        if self.cancel.is_cancelled() {
            return Err(AutomationError::Cancelled);
        }
        if now >= self.deadline {
            return Err(AutomationError::TimedOut);
        }
        Ok(())
    }

    /// Evaluate after an external owner services sessions and applies requests.
    /// Target service errors are returned without hiding other sessions' updates.
    pub fn poll_updates(
        &self,
        scheduler: &Scheduler,
        updates: &[SessionUpdate],
    ) -> Result<AutomationPoll, AutomationError> {
        self.check_status(Instant::now())?;
        check_updates(self.id, updates)?;
        self.poll(scheduler)
    }

    pub fn cancellation_handle(&self) -> AutomationCancel {
        self.cancel.clone()
    }

    pub fn deadline(&self) -> Instant {
        self.deadline
    }

    /// Evaluate without waiting, parsing pending output, or consuming updates.
    /// Service the scheduler first, then poll after host requests have been applied.
    /// Cancellation and the timeout take precedence over a matching condition.
    pub fn poll(&self, scheduler: &Scheduler) -> Result<AutomationPoll, AutomationError> {
        self.poll_at(scheduler, Instant::now())
    }

    fn poll_at(
        &self,
        scheduler: &Scheduler,
        now: Instant,
    ) -> Result<AutomationPoll, AutomationError> {
        match self.evaluate_at(scheduler, now)? {
            ConditionPoll::Pending { deadline } => Ok(AutomationPoll::Pending { deadline }),
            ConditionPoll::Matched { visible_text } => self
                .observation(scheduler, visible_text)
                .map(AutomationPoll::Matched),
        }
    }

    fn observation(
        &self,
        scheduler: &Scheduler,
        visible_text: Option<String>,
    ) -> Result<AutomationObservation, AutomationError> {
        let session = scheduler
            .session(self.id)
            .ok_or(AutomationError::MissingSession(self.id))?;
        match visible_text {
            Some(text) => Ok(AutomationObservation::with_text(session, text)),
            None => AutomationObservation::capture(session),
        }
    }

    fn evaluate_at(
        &self,
        scheduler: &Scheduler,
        now: Instant,
    ) -> Result<ConditionPoll, AutomationError> {
        self.check_status(now)?;
        let session = scheduler
            .session(self.id)
            .ok_or(AutomationError::MissingSession(self.id))?;
        let mut next = self.deadline;
        let mut visible_text = None;
        let matched = match &self.condition {
            AutomationCondition::VisibleText(needle) => {
                let fresh = self.input.as_ref().is_none_or(|input| {
                    session
                        .last_output_at()
                        .is_some_and(|last| last >= input.started)
                });
                if fresh {
                    let text = session
                        .read("viewport", "plain")
                        .map_err(AutomationError::Session)?;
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
            AutomationCondition::Idle(quiet) => {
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
            AutomationCondition::Exited => {
                session.mode() != SessionMode::Replay
                    && !session.is_alive()
                    && session.output_drained()
            }
            AutomationCondition::RevisionChanged(after) => session.revision() != *after,
            AutomationCondition::Prompt => {
                let fresh = self
                    .input
                    .as_ref()
                    .is_none_or(|input| session.prompt_start_revision() != input.prompt_revision);
                fresh && session.at_prompt().map_err(AutomationError::Session)?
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
    ) -> Result<AutomationObservation, AutomationError> {
        run_driver(
            scheduler,
            self.deadline,
            &self.cancel,
            drive,
            |scheduler, updates| self.poll_updates(scheduler, updates),
        )
    }
}

fn check_updates(id: SessionId, updates: &[SessionUpdate]) -> Result<(), AutomationError> {
    if let Some(error) = updates
        .iter()
        .filter(|update| update.id == id)
        .find_map(|update| update.error.as_ref())
    {
        return Err(AutomationError::Session(error.clone()));
    }
    Ok(())
}

fn run_driver(
    scheduler: &mut Scheduler,
    deadline: Instant,
    cancel: &AutomationCancel,
    mut drive: impl FnMut(&mut Scheduler, &[SessionUpdate]) -> crate::Result<()>,
    mut poll: impl FnMut(&mut Scheduler, &[SessionUpdate]) -> Result<AutomationPoll, AutomationError>,
) -> Result<AutomationObservation, AutomationError> {
    loop {
        if cancel.is_cancelled() {
            return Err(AutomationError::Cancelled);
        }
        if Instant::now() >= deadline {
            return Err(AutomationError::TimedOut);
        }
        let updates = scheduler.service();
        drive(scheduler, &updates).map_err(AutomationError::Driver)?;
        match poll(scheduler, &updates)? {
            AutomationPoll::Matched(observation) => return Ok(observation),
            AutomationPoll::Pending { deadline } => {
                scheduler.wait(Some(deadline.saturating_duration_since(Instant::now())));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{HostTransport, PtySize, SessionOptions};
    use std::io::{self, Write};

    struct Host;

    impl Write for Host {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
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

    fn attached(scheduler: &mut Scheduler) -> SessionId {
        scheduler
            .insert(Session::attach(SessionOptions::default(), Host).unwrap())
            .unwrap()
    }

    fn feed(scheduler: &mut Scheduler, id: SessionId, bytes: &[u8]) {
        scheduler
            .with_session(id, |session| session.feed(bytes))
            .unwrap()
            .1
            .unwrap();
    }

    fn matched(wait: &AutomationWait, scheduler: &Scheduler) -> AutomationObservation {
        match wait.poll(scheduler).unwrap() {
            AutomationPoll::Matched(observation) => observation,
            AutomationPoll::Pending { .. } => panic!("condition did not match"),
        }
    }

    #[test]
    fn host_text_wait_is_nonblocking_and_requires_fresh_output_after_input() {
        let mut scheduler = Scheduler::default();
        let id = attached(&mut scheduler);
        feed(&mut scheduler, id, b"old ready");
        let wait = AutomationWait::after_input(
            &mut scheduler,
            id,
            AutomationCondition::VisibleText("new ready".into()),
            Duration::from_secs(1),
            |session| session.send(b"command\r"),
        )
        .unwrap();
        assert!(matches!(
            wait.poll(&scheduler),
            Ok(AutomationPoll::Pending { .. })
        ));
        feed(&mut scheduler, id, b"\r\x1b[2Knew ready");
        let observation = matched(&wait, &scheduler);
        assert!(observation.visible_text.contains("new ready"));
        assert!(!observation.visible_text.contains("old ready"));
        assert_eq!(
            observation.session.revision,
            scheduler.session(id).unwrap().revision()
        );
    }

    #[test]
    fn visible_text_matches_the_viewport_not_the_hidden_active_screen() {
        let mut scheduler = Scheduler::default();
        let session = Session::replay(SessionOptions {
            columns: 20,
            rows: 2,
            ..SessionOptions::default()
        })
        .unwrap();
        let id = scheduler.insert(session).unwrap();
        feed(&mut scheduler, id, b"old-marker\r\nmiddle\r\nnew-marker");
        let wait = AutomationWait::new(
            &scheduler,
            id,
            AutomationCondition::VisibleText("old-marker".into()),
            Duration::from_secs(1),
        )
        .unwrap();
        assert!(matches!(
            wait.poll(&scheduler),
            Ok(AutomationPoll::Pending { .. })
        ));
        scheduler
            .with_session(id, |session| session.scroll(crate::ScrollNavigation::Top))
            .unwrap()
            .1
            .unwrap();
        let observation = matched(&wait, &scheduler);
        assert!(observation.visible_text.contains("old-marker"));
        assert!(!observation.visible_text.contains("new-marker"));
    }

    #[test]
    fn prompt_wait_does_not_reuse_a_stale_prompt_after_input() {
        let mut scheduler = Scheduler::default();
        let id = attached(&mut scheduler);
        feed(&mut scheduler, id, b"\x1b]133;A\x07> \x1b]133;B\x07");
        let current = AutomationWait::new(
            &scheduler,
            id,
            AutomationCondition::Prompt,
            Duration::from_secs(1),
        )
        .unwrap();
        matched(&current, &scheduler);
        let wait = AutomationWait::after_input(
            &mut scheduler,
            id,
            AutomationCondition::Prompt,
            Duration::from_secs(1),
            |session| session.send(b"command\r"),
        )
        .unwrap();
        feed(&mut scheduler, id, b"unrelated output");
        assert!(matches!(
            wait.poll(&scheduler),
            Ok(AutomationPoll::Pending { .. })
        ));
        feed(
            &mut scheduler,
            id,
            b"\x1b]133;C\x07done\r\n\x1b]133;D;0\x07\x1b]133;A\x07> \x1b]133;B\x07",
        );
        matched(&wait, &scheduler);
    }

    #[test]
    fn delayed_input_marker_does_not_reuse_the_prompt_that_preceded_input() {
        let mut scheduler = Scheduler::default();
        let id = attached(&mut scheduler);
        feed(&mut scheduler, id, b"\x1b]133;A\x07> ");
        let wait = AutomationWait::after_input(
            &mut scheduler,
            id,
            AutomationCondition::Prompt,
            Duration::from_secs(1),
            |session| session.send(b"command\r"),
        )
        .unwrap();
        feed(&mut scheduler, id, b"\x1b]133;B\x07");
        assert!(matches!(
            wait.poll(&scheduler),
            Ok(AutomationPoll::Pending { .. })
        ));
        feed(
            &mut scheduler,
            id,
            b"\x1b]133;C\x07done\r\n\x1b]133;D;0\x07\x1b]133;A\x07> \x1b]133;B\x07",
        );
        matched(&wait, &scheduler);
    }

    #[test]
    fn expired_input_wait_does_not_submit_input() {
        let mut scheduler = Scheduler::default();
        let id = attached(&mut scheduler);
        let called = std::cell::Cell::new(false);
        let result = AutomationWait::after_input(
            &mut scheduler,
            id,
            AutomationCondition::Prompt,
            Duration::ZERO,
            |_| {
                called.set(true);
                Ok(())
            },
        );
        assert!(matches!(result, Err(AutomationError::TimedOut)));
        assert!(!called.get());
    }

    #[test]
    fn idle_uses_output_time_including_replay_not_resize_or_input() {
        let mut scheduler = Scheduler::default();
        let id = scheduler
            .insert(Session::replay(SessionOptions::default()).unwrap())
            .unwrap();
        feed(&mut scheduler, id, b"output");
        let output = scheduler.session(id).unwrap().last_output_at().unwrap();
        let quiet = Duration::from_millis(20);
        let wait = AutomationWait::new(
            &scheduler,
            id,
            AutomationCondition::Idle(quiet),
            Duration::from_secs(1),
        )
        .unwrap();
        scheduler
            .with_session(id, |session| session.resize(100, 30, 8, 16))
            .unwrap()
            .1
            .unwrap();
        assert_eq!(
            scheduler.session(id).unwrap().last_output_at(),
            Some(output)
        );
        assert!(matches!(
            wait.poll_at(&scheduler, output + quiet - Duration::from_nanos(1)),
            Ok(AutomationPoll::Pending { deadline }) if deadline == output + quiet
        ));
        assert!(matches!(
            wait.poll_at(&scheduler, output + quiet),
            Ok(AutomationPoll::Matched(_))
        ));
        feed(&mut scheduler, id, b"more");
        let newer = scheduler.session(id).unwrap().last_output_at().unwrap();
        assert!(matches!(
            wait.poll_at(&scheduler, newer + quiet - Duration::from_nanos(1)),
            Ok(AutomationPoll::Pending { deadline }) if deadline == newer + quiet
        ));

        let host = attached(&mut scheduler);
        let wait = AutomationWait::after_input(
            &mut scheduler,
            host,
            AutomationCondition::Idle(quiet),
            Duration::from_secs(1),
            |session| session.send(b"input"),
        )
        .unwrap();
        let since = wait.input.as_ref().unwrap().started;
        assert!(matches!(
            wait.poll_at(&scheduler, since + quiet),
            Ok(AutomationPoll::Matched(_))
        ));
    }

    #[test]
    fn replay_is_not_exit_and_host_exit_keeps_final_text() {
        let mut scheduler = Scheduler::default();
        let replay = scheduler
            .insert(Session::replay(SessionOptions::default()).unwrap())
            .unwrap();
        let wait = AutomationWait::new(
            &scheduler,
            replay,
            AutomationCondition::Exited,
            Duration::from_secs(1),
        )
        .unwrap();
        assert!(matches!(
            wait.poll(&scheduler),
            Ok(AutomationPoll::Pending { .. })
        ));
        let id = attached(&mut scheduler);
        let wait = AutomationWait::new(
            &scheduler,
            id,
            AutomationCondition::Exited,
            Duration::from_secs(1),
        )
        .unwrap();
        feed(&mut scheduler, id, b"final output");
        scheduler
            .with_session(id, |session| session.finish_attached(7))
            .unwrap()
            .1
            .unwrap();
        let observation = matched(&wait, &scheduler);
        assert_eq!(observation.session.exit_code, Some(7));
        assert!(observation.output_drained);
        assert!(observation.visible_text.contains("final output"));
    }

    #[test]
    fn revision_wait_after_input_excludes_the_input_revision() {
        let mut scheduler = Scheduler::default();
        let id = attached(&mut scheduler);
        let before = scheduler.session(id).unwrap().revision();
        let wait = AutomationWait::after_input(
            &mut scheduler,
            id,
            AutomationCondition::RevisionChanged(before),
            Duration::from_secs(1),
            |session| session.send(b"input"),
        )
        .unwrap();
        assert!(matches!(
            wait.poll(&scheduler),
            Ok(AutomationPoll::Pending { .. })
        ));
        feed(&mut scheduler, id, b"response");
        matched(&wait, &scheduler);
    }

    #[test]
    fn driver_delivers_other_sessions_updates_and_host_requests() {
        let mut scheduler = Scheduler::default();
        let target = attached(&mut scheduler);
        let other = attached(&mut scheduler);
        let wake = scheduler.wake_handle();
        let (send, receive) = std::sync::mpsc::channel();
        let wait = AutomationWait::new(
            &scheduler,
            target,
            AutomationCondition::VisibleText("host response".into()),
            Duration::from_secs(1),
        )
        .unwrap();
        let producer = std::thread::spawn(move || {
            send.send(b"host response".as_slice()).unwrap();
            wake.wake();
        });
        let mut delivered = Vec::new();
        let observation = wait
            .run(&mut scheduler, |scheduler, updates| {
                delivered.extend(updates.iter().map(|update| update.id));
                for bytes in receive.try_iter() {
                    scheduler
                        .with_session(target, |session| session.feed(bytes))
                        .unwrap()
                        .1?;
                }
                Ok(())
            })
            .unwrap();
        producer.join().unwrap();
        assert!(delivered.contains(&target));
        assert!(delivered.contains(&other));
        assert!(observation.visible_text.contains("host response"));
    }

    #[test]
    fn cancellation_wakes_a_driver_without_output_or_sleeping() {
        let mut scheduler = Scheduler::default();
        let id = attached(&mut scheduler);
        let wait = AutomationWait::new(
            &scheduler,
            id,
            AutomationCondition::VisibleText("never".into()),
            Duration::from_secs(1),
        )
        .unwrap();
        let cancel = wait.cancellation_handle();
        let (send, receive) = std::sync::mpsc::sync_channel(1);
        let producer = std::thread::spawn(move || {
            receive.recv().unwrap();
            cancel.cancel();
        });
        let mut signal = Some(send);
        let result = wait.run(&mut scheduler, |_, _| {
            if let Some(send) = signal.take() {
                send.send(()).unwrap();
            }
            Ok(())
        });
        producer.join().unwrap();
        assert!(matches!(result, Err(AutomationError::Cancelled)));
    }

    #[test]
    fn timeout_cancel_and_removed_session_are_terminal_errors() {
        let mut scheduler = Scheduler::default();
        let id = attached(&mut scheduler);
        let wait = AutomationWait::new(
            &scheduler,
            id,
            AutomationCondition::Prompt,
            Duration::from_secs(1),
        )
        .unwrap();
        assert!(matches!(
            wait.poll_at(&scheduler, wait.deadline()),
            Err(AutomationError::TimedOut)
        ));
        scheduler.remove(id).unwrap();
        assert!(
            matches!(wait.poll(&scheduler), Err(AutomationError::MissingSession(missing)) if missing == id)
        );
        wait.cancellation_handle().cancel();
        assert!(matches!(
            wait.poll(&scheduler),
            Err(AutomationError::Cancelled)
        ));
        assert!(matches!(
            AutomationWait::new(&scheduler, id, AutomationCondition::Prompt, Duration::from_secs(1)),
            Err(AutomationError::MissingSession(missing)) if missing == id
        ));
    }

    #[cfg(all(feature = "pty", unix))]
    #[test]
    fn real_pty_exit_wait_drains_bounded_output_before_observation() {
        use crate::SchedulerConfig;
        use std::{num::NonZeroUsize, process::Command};

        let mut scheduler = Scheduler::new(SchedulerConfig {
            bytes_per_session: NonZeroUsize::new(1).unwrap(),
            ..SchedulerConfig::default()
        });
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "i=0; while [ \"$i\" -lt 4000 ]; do printf 'line\\n'; i=$((i+1)); done; IFS= read -r ignored; printf final-marker; exit 7"]);
        let id = scheduler
            .spawn_command(SessionOptions::default(), command)
            .unwrap();
        let wait = AutomationWait::new(
            &scheduler,
            id,
            AutomationCondition::Exited,
            Duration::from_secs(3),
        )
        .unwrap();
        let mut output_turns = 0;
        let mut gate_sent = false;
        let observation = wait
            .run(&mut scheduler, |scheduler, updates| {
                let turns = updates
                    .iter()
                    .filter(|update| update.id == id && update.bytes_consumed != 0)
                    .count();
                output_turns += turns;
                if turns != 0 && !gate_sent {
                    // Final output cannot exist in the first serviced buffer.
                    scheduler
                        .with_session(id, |session| session.send(b"\n"))
                        .unwrap()
                        .1?;
                    gate_sent = true;
                }
                Ok(())
            })
            .unwrap();
        assert!(output_turns > 1);
        assert_eq!(observation.session.exit_code, Some(7));
        assert!(observation.output_drained);
        assert!(observation.visible_text.contains("final-marker"));
    }

    #[cfg(all(feature = "pty", unix))]
    #[test]
    fn real_pty_input_wait_returns_the_new_response() {
        use std::process::Command;

        let mut scheduler = Scheduler::default();
        let mut command = Command::new("/bin/sh");
        command.args([
            "-c",
            "printf 'ready\\n'; IFS= read -r answer; printf 'reply:%s' \"$answer\"",
        ]);
        let id = scheduler
            .spawn_command(SessionOptions::default(), command)
            .unwrap();
        AutomationWait::new(
            &scheduler,
            id,
            AutomationCondition::VisibleText("ready".into()),
            Duration::from_secs(3),
        )
        .unwrap()
        .run(&mut scheduler, |_, _| Ok(()))
        .unwrap();
        let wait = AutomationWait::after_input(
            &mut scheduler,
            id,
            AutomationCondition::VisibleText("reply:hello".into()),
            Duration::from_secs(3),
            |session| session.send(b"hello\n"),
        )
        .unwrap();
        let observation = wait.run(&mut scheduler, |_, _| Ok(())).unwrap();
        assert!(observation.visible_text.contains("reply:hello"));
    }
}
