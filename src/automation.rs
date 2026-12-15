//! Event-driven waits and bounded command execution on scheduler owner threads.
//!
//! `poll` only inspects current state. Hosts can keep their own event loop,
//! service sessions, and poll after each notification or returned deadline.
//! `run` supplies a blocking driver for callers that do not have an event loop.
#![forbid(unsafe_code)]

mod driver;
#[cfg(feature = "pty")]
pub mod execute;
pub mod owner;
mod sequence;
mod text;
mod wait;

#[cfg(feature = "pty")]
pub use execute::{Execute, ExecuteOptions, ExecutionOutput, ExecutionStatus, execute};
pub use sequence::{Sequence, SequenceBudget};

use crate::{SchedulerWake, Session, SessionId, SessionInfo, TerminalIntelligence};
use std::{
    fmt,
    sync::{Arc, atomic::AtomicBool},
    time::{Duration, Instant},
};

/// Conditions inspect native VT state, not raw escape sequences or event retention.
#[derive(Clone, Debug, PartialEq, Eq)]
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
}

/// A fresh snapshot captured only when a condition matches, or on explicit request.
/// Terminal text and child-reported intelligence remain untrusted data.
#[derive(Clone, Debug)]
pub struct Observation {
    pub session: SessionInfo,
    pub visible_text: String,
    pub intelligence: TerminalIntelligence,
    pub last_output_at: Option<Instant>,
    pub output_drained: bool,
}

impl Observation {
    /// Capture current state without servicing the scheduler or waiting for output.
    /// The owner must service pending output first when a drained snapshot is needed.
    pub fn capture(session: &Session) -> crate::Result<Self, Error> {
        let visible_text = session.read("viewport", "plain").map_err(Error::Session)?;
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
pub enum Error {
    MissingSession(SessionId),
    Cancelled,
    TimedOut,
    DeadlineOverflow,
    /// An encoded keyboard or mouse action cannot fit in one poll's byte budget.
    InputExceedsBudget {
        limit: usize,
    },
    Session(crate::Error),
    Driver(crate::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingSession(id) => write!(f, "session {id} is not scheduled"),
            Self::Cancelled => f.write_str("automation wait cancelled"),
            Self::TimedOut => f.write_str("automation wait timed out"),
            Self::DeadlineOverflow => f.write_str("automation timeout exceeds the clock range"),
            Self::InputExceedsBudget { limit } => {
                write!(f, "automation input exceeds the {limit}-byte poll budget")
            }
            Self::Session(error) => write!(f, "automation session error: {error}"),
            Self::Driver(error) => write!(f, "automation driver error: {error}"),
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
