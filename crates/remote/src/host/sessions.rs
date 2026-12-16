use super::*;
use terminal_engine::Session;

/// Borrowed access to sessions that remain on the application's owning thread.
/// Implementations must retain session identity and refresh their own scheduling after mutation.
/// The supplied map implementation leaves scheduling to the application's `SessionService` loop.
pub trait HostedSessions {
    fn session(&self, id: SessionId) -> Option<&Session>;

    fn with_session<R>(
        &mut self,
        id: SessionId,
        mutate: impl FnOnce(&mut Session) -> R,
    ) -> Option<(SessionId, R)>;

    /// Scheduler-backed implementations return their original notification handle.
    /// Direct session owners use `Host::embedded_with_waker` instead.
    fn scheduler_wake(&self) -> Option<SchedulerWake> {
        None
    }
}

impl HostedSessions for Scheduler {
    fn session(&self, id: SessionId) -> Option<&Session> {
        Scheduler::session(self, id)
    }

    fn with_session<R>(
        &mut self,
        id: SessionId,
        mutate: impl FnOnce(&mut Session) -> R,
    ) -> Option<(SessionId, R)> {
        Scheduler::with_session(self, id, mutate)
    }

    fn scheduler_wake(&self) -> Option<SchedulerWake> {
        Some(self.wake_handle())
    }
}

impl<T: HostedSessions + ?Sized> HostedSessions for &mut T {
    fn session(&self, id: SessionId) -> Option<&Session> {
        (**self).session(id)
    }

    fn with_session<R>(
        &mut self,
        id: SessionId,
        mutate: impl FnOnce(&mut Session) -> R,
    ) -> Option<(SessionId, R)> {
        (**self).with_session(id, mutate)
    }

    fn scheduler_wake(&self) -> Option<SchedulerWake> {
        (**self).scheduler_wake()
    }
}

impl HostedSessions for HashMap<SessionId, Session> {
    fn session(&self, id: SessionId) -> Option<&Session> {
        self.get(&id)
    }

    fn with_session<R>(
        &mut self,
        id: SessionId,
        mutate: impl FnOnce(&mut Session) -> R,
    ) -> Option<(SessionId, R)> {
        let session = self.get_mut(&id)?;
        let result = mutate(session);
        Some((session.id(), result))
    }
}

#[derive(Clone)]
pub(super) enum OwnerWake {
    Scheduler(SchedulerWake),
    External(Arc<dyn Fn() + Send + Sync>),
}

impl OwnerWake {
    pub(super) fn wake(&self) -> bool {
        match self {
            Self::Scheduler(wake) => wake.wake(),
            Self::External(wake) => {
                wake();
                true
            }
        }
    }
}

// Track native mutations so direct owners schedule a service turn before parking.
pub(super) struct TurnSessions<'a, T> {
    pub sessions: &'a mut T,
    pub mutated: bool,
}

impl<T: HostedSessions> HostedSessions for TurnSessions<'_, T> {
    fn session(&self, id: SessionId) -> Option<&Session> {
        self.sessions.session(id)
    }

    fn with_session<R>(
        &mut self,
        id: SessionId,
        mutate: impl FnOnce(&mut Session) -> R,
    ) -> Option<(SessionId, R)> {
        let mutated = &mut self.mutated;
        self.sessions.with_session(id, |session| {
            *mutated = true;
            mutate(session)
        })
    }
}
