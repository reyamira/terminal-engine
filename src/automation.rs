//! Event-driven waits and bounded command execution on scheduler owner threads.
//!
//! `poll` only inspects current state. Hosts can keep their own event loop,
//! service sessions, and poll after each notification or returned deadline.
//! `run` supplies a blocking driver for callers that do not have an event loop.
#![forbid(unsafe_code)]

mod actions;
mod capture;
mod conditions;
mod driver;
#[cfg(feature = "pty")]
pub mod execute;
pub mod owner;
#[cfg(all(feature = "recording", feature = "pty"))]
pub mod reproduction;
mod sequence;
mod subscription;
mod text;
mod wait;
pub mod workflow;

pub use actions::{RevisionGuard, conditional_action};
pub use capture::{
    Capture, CaptureEvidence, CaptureOutcome, CapturePoll, CaptureStatus, SynchronizationRelease,
    SynchronizationState,
};
pub use conditions::{SignalCondition, TerminalMode};
#[cfg(feature = "pty")]
pub use execute::{Execute, ExecuteOptions, ExecutionOutput, ExecutionStatus, execute};
pub use sequence::{Sequence, SequenceBudget};
pub use subscription::Subscription;

use crate::{SchedulerWake, Session, SessionId, SessionInfo, TerminalIntelligence};
use std::{
    fmt,
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};
use web_time::Instant;

/// Conditions inspect native state and explicit reports, never inferred screen content.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Condition {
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
    All(Vec<Condition>),
    Any(Vec<Condition>),
    Not(Box<Condition>),
    SignalRevisionChanged(u64),
    ShellPhase(crate::ShellPhase),
    CommandCompleted {
        after_revision: u64,
        exit_code: Option<i32>,
    },
    ProgramStatus {
        id: String,
        state: crate::ProgramState,
    },
    Context {
        id: Option<String>,
        kind: Option<crate::ExecutionContextKind>,
    },
    Mode {
        mode: TerminalMode,
        enabled: bool,
    },
    Geometry {
        columns: u32,
        rows: u32,
    },
    /// The native hold is inactive, not merely past a presentation fail-safe.
    SynchronizedOutputReleased,
    /// Current-state predicate with a signal-revision freshness gate.
    /// Nested `SignalState` predicates require fresh evidence for the matching signal.
    Fresh {
        after_revision: u64,
        condition: Box<Condition>,
    },
    /// An exact, retained signal transition. Lost history returns `SignalGap`.
    SignalAfter {
        after_revision: u64,
        signal: SignalCondition,
    },
    /// Current reported state. Missing evidence remains unknown under negation.
    SignalState(SignalCondition),
    /// A retained session event. Lost history returns `EventGap`.
    EventAfter {
        cursor: u64,
        kind: Option<String>,
    },
}

/// A fresh snapshot captured only when a condition matches, or on explicit request.
/// Terminal text and child-reported intelligence remain untrusted data.
#[derive(Clone, Debug)]
pub struct Observation {
    pub session: SessionInfo,
    pub revisions: RevisionGuard,
    pub visible_text: String,
    pub intelligence: TerminalIntelligence,
    pub last_output_at: Option<Instant>,
    pub output_drained: bool,
    pub synchronization: SynchronizationState,
}

impl Observation {
    /// Capture current state without servicing the scheduler or waiting for output.
    /// The owner must service pending output first when a drained snapshot is needed.
    pub fn capture(session: &Session) -> crate::Result<Self, Error> {
        let visible_text = session
            .read(crate::ReadScope::Viewport, crate::ReadFormat::Plain)
            .map_err(Error::Session)?;
        Self::with_text(session, visible_text)
    }

    fn with_text(session: &Session, visible_text: String) -> crate::Result<Self, Error> {
        Ok(Self {
            session: session.info(),
            revisions: RevisionGuard::capture(session),
            visible_text,
            intelligence: session.intelligence(),
            last_output_at: session.last_output_at(),
            output_drained: session.output_drained(),
            synchronization: session.synchronized_output().map_err(Error::Session)?,
        })
    }
}

/// A thread-safe, one-way cancellation request, tied to the owning scheduler.
#[derive(Clone)]
pub struct Cancel {
    cancelled: Arc<AtomicBool>,
    wake: SchedulerWake,
}

#[derive(Debug)]
pub enum Poll {
    /// Recheck on a scheduler notification, or at this deadline, whichever is first.
    /// Sequences return an immediate deadline when bounded work needs another turn.
    /// Other deadlines represent idle, pacing, delay, or total timeout boundaries.
    Pending {
        deadline: Instant,
    },
    Matched(Observation),
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    MissingSession(SessionId),
    Cancelled,
    TimedOut,
    AlreadyCompleted,
    DeadlineOverflow,
    /// Received output must be applied before establishing an input boundary.
    /// No input was submitted by the rejected operation.
    PendingOutput,
    /// An encoded keyboard or mouse action cannot fit in one poll's byte budget.
    InputExceedsBudget {
        limit: usize,
    },
    Session(crate::Error),
    StaleRevision {
        expected: RevisionGuard,
        actual: RevisionGuard,
    },
    SignalGap {
        after_revision: u64,
        oldest_revision: u64,
    },
    EventGap {
        cursor: u64,
        oldest_sequence: u64,
    },
    Driver(crate::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingSession(id) => write!(f, "session {id} is not scheduled"),
            Self::Cancelled => f.write_str("automation wait cancelled"),
            Self::TimedOut => f.write_str("automation wait timed out"),
            Self::AlreadyCompleted => f.write_str("automation capture already completed"),
            Self::DeadlineOverflow => f.write_str("automation timeout exceeds the clock range"),
            Self::PendingOutput => {
                f.write_str("automation input requires service of pending output")
            }
            Self::InputExceedsBudget { limit } => {
                write!(f, "automation input exceeds the {limit}-byte poll budget")
            }
            Self::Session(error) => write!(f, "automation session error: {error}"),
            Self::Driver(error) => write!(f, "automation driver error: {error}"),
            Self::StaleRevision { .. } => {
                f.write_str("automation action rejected a stale revision")
            }
            Self::SignalGap {
                after_revision,
                oldest_revision,
            } => write!(
                f,
                "signal history gap after {after_revision}; oldest is {oldest_revision}"
            ),
            Self::EventGap {
                cursor,
                oldest_sequence,
            } => write!(
                f,
                "event history gap after {cursor}; oldest is {oldest_sequence}"
            ),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Session(error) | Self::Driver(error) => Some(error),
            _ => None,
        }
    }
}

struct InputBoundary {
    started: Instant,
    prompt_revision: u64,
    revision: u64,
    signal_revision: u64,
    event_cursor: u64,
    visible_text: Option<String>,
}

enum ConditionPoll {
    Pending { deadline: Instant },
    Matched { visible_text: Option<String> },
}

/// A bounded wait that does not own or borrow the scheduler between polls.
/// Cancellation is permanent. Drop the wait and its cancellation handles when done.
pub struct Wait {
    id: SessionId,
    condition: Condition,
    started: Instant,
    deadline: Instant,
    cancel: Cancel,
    input: Option<InputBoundary>,
}

#[cfg(test)]
mod tests;
