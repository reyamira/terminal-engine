use super::{Scheduler, SchedulerWake, Wake};
#[cfg(feature = "pty")]
use super::{SessionId, SessionWake};
#[cfg(feature = "pty")]
use std::sync::{Arc, atomic::AtomicBool};
use std::{
    sync::{atomic::Ordering, mpsc::RecvTimeoutError},
    time::Duration,
};
use web_time::Instant;

impl SchedulerWake {
    /// Whether both handles notify the same scheduler owner.
    pub fn same_owner(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.alive, &other.alive)
    }

    /// Coalesce notifications until the owner receives the preceding wake.
    /// Returns false if the scheduler has been dropped.
    pub fn wake(&self) -> bool {
        if !self.alive.load(Ordering::Acquire) {
            return false;
        }
        if self.pending.swap(true, Ordering::AcqRel) {
            return true;
        }
        if self.sender.send(Wake::Host).is_err() {
            self.pending.store(false, Ordering::Release);
            return false;
        }
        self.notify_owner();
        true
    }

    pub(super) fn notify_owner(&self) {
        let callback = self.callback.lock().unwrap().clone();
        if let Some(callback) = callback {
            callback();
        }
    }
}

#[cfg(feature = "pty")]
impl SessionWake {
    pub(super) fn notify(&self) {
        if self.active.load(Ordering::Acquire) && !self.pending.swap(true, Ordering::AcqRel) {
            let _ = self.sender.send(Wake::Session(self.id, self.token.clone()));
            self.host.notify_owner();
        }
    }
}

impl Scheduler {
    /// Notify an external event loop instead of requiring `wait`.
    /// The callback can run on a producer thread and must not block.
    /// It must schedule owner-thread service, not call the scheduler directly.
    /// Existing ready work triggers the newly installed callback immediately.
    /// Use `next_deadline` to arm host-owned animation and maintenance timers.
    pub fn set_waker(&mut self, waker: Option<std::sync::Arc<dyn Fn() + Send + Sync>>) {
        *self.host.callback.lock().unwrap() = waker;
        self.receive_ready();
        self.queue_deadlines();
        if !self.ready.is_empty() || self.host_ready {
            self.host.notify_owner();
        }
    }

    /// Wait for PTY readiness, host requests, animation, or inactive compression.
    /// `None` waits indefinitely when no native work is scheduled. Returns false
    /// only when the caller's timeout expires without work. This does not parse.
    pub fn wait(&mut self, timeout: Option<Duration>) -> bool {
        self.wait_until(timeout.and_then(|duration| Instant::now().checked_add(duration)))
    }

    /// Keep absolute deadlines intact for owner loops that already have one.
    pub(crate) fn wait_until(&mut self, limit: Option<Instant>) -> bool {
        loop {
            self.receive_ready();
            self.queue_deadlines();
            let host_ready = std::mem::take(&mut self.host_ready);
            if !self.ready.is_empty() || host_ready {
                return true;
            }
            let deadline = match (limit, self.next_deadline()) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            if let Some(due) = deadline {
                let now = Instant::now();
                if due <= now {
                    if limit.is_some_and(|limit| limit <= now) {
                        // Stale notifications must not hide a valid wake behind
                        // the bounded bookkeeping batch, even for a zero timeout.
                        match self.receiver.try_recv() {
                            Ok(wake) => self.accept(wake),
                            Err(_) => return false,
                        }
                    }
                    continue;
                }
                match self
                    .receiver
                    .recv_timeout(due.saturating_duration_since(now))
                {
                    Ok(wake) => self.accept(wake),
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => return false,
                }
            } else {
                match self.receiver.recv() {
                    Ok(wake) => self.accept(wake),
                    Err(_) => return false,
                }
            }
        }
    }

    #[cfg(feature = "pty")]
    pub(super) fn session_wake(&self, id: SessionId) -> Arc<SessionWake> {
        Arc::new(SessionWake {
            id,
            token: Arc::new(()),
            sender: self.host.sender.clone(),
            pending: AtomicBool::new(true),
            active: AtomicBool::new(true),
            host: self.host.clone(),
        })
    }

    fn accept(&mut self, wake: Wake) {
        match wake {
            Wake::Host => {
                self.host.pending.store(false, Ordering::Release);
                self.host_ready = true;
            }
            #[cfg(feature = "pty")]
            Wake::Session(id, token) => {
                if let Some(entry) = self.sessions.get_mut(&id) {
                    if Arc::ptr_eq(&entry.wake.token, &token) && !entry.queued && !entry.suspended {
                        entry.queued = true;
                        self.ready.push_back(id);
                    }
                }
            }
        }
    }

    pub(super) fn receive_ready(&mut self) {
        // Bound bookkeeping too, including stale notifications from removals.
        for _ in 0..256 {
            match self.receiver.try_recv() {
                Ok(wake) => self.accept(wake),
                Err(_) => return,
            }
        }
        // A full bookkeeping batch can hide a later live edge behind stale wakes.
        self.host.notify_owner();
    }

    pub(super) fn queue_deadlines(&mut self) {
        let now = Instant::now();
        for _ in 0..256 {
            let Some(&(due, id)) = self.deadlines.first() else {
                return;
            };
            if due > now {
                return;
            }
            self.deadlines.pop_first();
            let entry = self.sessions.get_mut(&id).unwrap();
            entry.deadline = None;
            if !entry.queued {
                entry.queued = true;
                self.ready.push_back(id);
            }
        }
    }
}
