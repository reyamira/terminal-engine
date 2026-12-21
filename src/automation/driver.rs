use super::{Cancel, Error, Observation, Poll};
use crate::{Scheduler, SessionId, SessionUpdate};
use std::sync::atomic::Ordering;
use web_time::Instant;

impl Cancel {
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

pub(super) fn check_updates(id: SessionId, updates: &[SessionUpdate]) -> crate::Result<(), Error> {
    if let Some(error) = updates
        .iter()
        .filter(|update| update.id == id)
        .find_map(|update| update.error.as_ref())
    {
        return Err(Error::Session(error.clone()));
    }
    Ok(())
}

pub(super) fn run_driver(
    scheduler: &mut Scheduler,
    deadline: Instant,
    cancel: &Cancel,
    mut drive: impl FnMut(&mut Scheduler, &[SessionUpdate]) -> crate::Result<()>,
    mut poll: impl FnMut(&mut Scheduler, &[SessionUpdate]) -> crate::Result<Poll, Error>,
) -> crate::Result<Observation, Error> {
    loop {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if Instant::now() >= deadline {
            return Err(Error::TimedOut);
        }
        let updates = scheduler.service();
        drive(scheduler, &updates).map_err(Error::Driver)?;
        match poll(scheduler, &updates)? {
            Poll::Matched(observation) => return Ok(observation),
            Poll::Pending { deadline } => {
                scheduler.wait_until(Some(deadline));
            }
        }
    }
}
