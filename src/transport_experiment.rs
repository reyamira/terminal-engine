//! Experimental owned-PTY scheduling. Selection affects only spawns on the
//! calling thread. Existing sessions keep their transport until drop.
use std::cell::Cell;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    /// One I/O worker and one supervisor per session.
    Dedicated,
    /// One combined worker per session.
    Integrated,
    /// Descriptor-scanning control for comparing shard counts.
    PollSharded,
    /// Persistent kernel readiness with direct per-shard service.
    Sharded,
}

thread_local! {
    static LIMIT: Cell<Option<usize>> = const { Cell::new(None) };
    static BACKEND: Cell<Backend> = const { Cell::new(if cfg!(feature = "shared-io") {
        Backend::Sharded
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

/// Override adaptive placement for newly spawned sessions on this thread.
/// Existing workers remain available; no live PTY changes owners.
pub fn with_shard_limit<T>(limit: usize, f: impl FnOnce() -> T) -> T {
    assert!((1..=64).contains(&limit), "shard limit must be 1..=64");
    struct Restore(Option<usize>);
    impl Drop for Restore {
        fn drop(&mut self) {
            LIMIT.set(self.0);
        }
    }
    let _restore = Restore(LIMIT.replace(Some(limit)));
    f()
}

pub(crate) fn shard_limit(active: usize) -> usize {
    LIMIT.get().unwrap_or_else(|| {
        let cpus = std::thread::available_parallelism().map_or(1, usize::from);
        // The paired release sweep favored two workers at 32 PTYs. Beyond
        // four, extra workers cost CPU without a consistent latency gain.
        active.div_ceil(16).clamp(1, cpus.min(4))
    })
}
