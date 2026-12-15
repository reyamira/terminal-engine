//! Experimental owned-PTY scheduling. Selection affects only spawns on the
//! calling thread. Existing sessions keep their transport until drop.
use std::cell::Cell;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    /// One I/O worker and one supervisor per session.
    Dedicated,
    /// Mio dispatcher and two service workers, with per-child supervisors.
    Mio,
    /// One combined worker per session.
    Integrated,
    /// Dedicated I/O workers and one supervisor for all children.
    SharedSupervisor,
    /// Four groups of combined I/O and lifecycle workers.
    Sharded,
    /// One combined worker across sessions.
    Unified,
}

thread_local! {
    static BACKEND: Cell<Backend> = const { Cell::new(if cfg!(feature = "shared-io") {
        Backend::Mio
    } else {
        Backend::Dedicated
    }) };
}

pub(crate) fn current() -> Backend {
    BACKEND.get()
}

/// Select a backend for the duration of `f`, including nested scopes.
pub fn with_backend<T>(backend: Backend, f: impl FnOnce() -> T) -> T {
    struct Restore(Backend);
    impl Drop for Restore {
        fn drop(&mut self) {
            BACKEND.set(self.0);
        }
    }
    let _restore = Restore(BACKEND.replace(backend));
    f()
}

/// Print aggregate Mio dispatch timings when `TERMINAL_ENGINE_MIO_TIMING` is set.
pub fn report_timing() {
    crate::pty::shared::report_timing();
}
