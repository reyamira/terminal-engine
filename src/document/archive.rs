//! Durable history contains completed command records, not native state, input or credentials.
//! Queue admission is nonblocking. One writer batches commits across an operator's sessions.

mod history;
pub use history::{ArchiveHistoryCursor, ArchiveHistoryPage, ArchivedExecution};
mod query;
mod storage;
pub use query::{ArchiveCursor, ArchivePage, ArchiveQuery};
#[cfg(test)]
mod tests;

use super::{Boundary, Command, Output, Reference};
use crate::{Error, ErrorKind, Result, SessionId, ShellProtocol};
use serde::{Deserialize, Serialize};
use std::{
    fmt,
    path::Path,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
};

/// Bounds on all sessions together. Bytes count serialized records, not database pages.
#[derive(Debug, Clone, Copy)]
pub struct ArchiveLimits {
    pub max_commands: u64,
    pub max_bytes: u64,
}

impl Default for ArchiveLimits {
    fn default() -> Self {
        Self {
            max_commands: 4096,
            max_bytes: 64 << 20,
        }
    }
}

/// Historical evidence only. The source UUID is never a handle for a new session.
#[derive(Debug, Serialize, Deserialize)]
pub struct ArchivedCommand {
    pub source: SessionId,
    pub reference: Reference,
    pub protocol: ShellProtocol,
    pub boundary: Boundary,
    pub exit_code: Option<i32>,
    pub output: Output,
}

/// Local history for one trust domain. No remote grant provides access to this database.
/// Output may contain secrets. Use an operator-controlled path outside file shares.
/// Clones share a single writer. The last handle drains and joins it on drop.
#[derive(Clone)]
pub struct Archive(Arc<Inner>);

impl fmt::Debug for Archive {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Archive").finish_non_exhaustive()
    }
}

const QUEUE_BYTES: usize = 16 << 20;
const QUEUE_ENTRIES: usize = 256;

enum Work {
    Append(ArchivedExecution),
    Flush(mpsc::Sender<()>),
}

struct Inner {
    queue: Option<mpsc::SyncSender<Work>>,
    state: Arc<State>,
    writer: Option<JoinHandle<()>>,
    id: uuid::Uuid,
}

struct State {
    store: storage::Store,
    pending: AtomicUsize,
    failure: OnceLock<Error>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.queue.take();
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
    }
}

impl Archive {
    /// Open or create a private database. Opening applies the new retention limits.
    /// Call outside latency-sensitive event loops, as with `flush` and `page`.
    pub fn open(path: impl AsRef<Path>, limits: ArchiveLimits) -> Result<Self> {
        let state = Arc::new(State {
            store: storage::Store::open(path.as_ref(), limits)?,
            pending: AtomicUsize::new(0),
            failure: OnceLock::new(),
        });
        let (queue, receive) = mpsc::sync_channel(QUEUE_ENTRIES);
        let background = state.clone();
        let writer = thread::Builder::new()
            .name("terminal-history".into())
            .spawn(move || {
                background.write(&receive);
            })?;
        Ok(Self(Arc::new(Inner {
            queue: Some(queue),
            state,
            writer: Some(writer),
            id: uuid::Uuid::new_v4(),
        })))
    }

    /// Check for an incomplete archive without blocking. Backpressure or disk errors
    /// permanently stop admission on this handle, never terminal parsing or display.
    pub fn status(&self) -> Result<()> {
        if let Some(error) = self.0.state.failure.get() {
            return Err(error.clone());
        }
        if self.0.writer.as_ref().is_some_and(JoinHandle::is_finished) {
            return Err(Error::from("history writer stopped"));
        }
        Ok(())
    }

    /// Wait for previously admitted commands to commit and report any capture gap.
    pub fn flush(&self) -> Result<()> {
        let (sent, ack) = mpsc::channel();
        let queued = self.0.queue.as_ref().unwrap().send(Work::Flush(sent));
        if queued.is_err() || ack.recv().is_err() {
            self.status()?;
            return Err(Error::from("history writer stopped"));
        }
        self.status()
    }

    /// Return committed commands in insertion order after an exclusive database cursor.
    /// Start at zero. A gap in cursors indicates eviction. At most 256 records and
    /// 8 MiB of encoded data are returned. An empty page means end of history.
    pub fn page(&self, after: u64, limit: usize) -> Result<Vec<(u64, ArchivedCommand)>> {
        self.0.state.store.page(after, limit)
    }

    pub(super) fn enqueue(&self, source: SessionId, command: &Command) {
        let state = &self.0.state;
        if state.failure.get().is_some() {
            return;
        }
        let bytes = command.output.text().map_or(0, str::len);
        let reserved = state
            .pending
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                n.checked_add(bytes).filter(|&total| total <= QUEUE_BYTES)
            });
        if reserved.is_ok() {
            let entry = ArchivedExecution {
                command: ArchivedCommand {
                    source,
                    reference: command.reference,
                    protocol: command.protocol,
                    boundary: command.boundary,
                    exit_code: command.exit_code,
                    output: command.output.clone(),
                },
                command_id: Some(command.command_id),
                execution: Some(command.execution),
            };
            if self
                .0
                .queue
                .as_ref()
                .unwrap()
                .try_send(Work::Append(entry))
                .is_ok()
            {
                return;
            }
            state.pending.fetch_sub(bytes, Ordering::Relaxed);
        }
        let _ = state.failure.set(Error::new(
            ErrorKind::LimitExceeded,
            "history queue full or closed; capture stopped",
        ));
    }
}

impl State {
    fn write(&self, receiver: &mpsc::Receiver<Work>) {
        let mut batch = Vec::new();
        while let Ok(first) = receiver.recv() {
            let mut barrier = None;
            for work in std::iter::once(first)
                .chain(receiver.try_iter())
                .take(QUEUE_ENTRIES)
            {
                match work {
                    Work::Append(entry) => batch.push(entry),
                    Work::Flush(signal) => {
                        barrier = Some(signal);
                        break;
                    }
                }
            }
            if !batch.is_empty() {
                if let Err(error) = self.store.append(&batch) {
                    // Record the cause before dropping a pending flush acknowledgement.
                    let _ = self.failure.set(error);
                    return;
                }
                let bytes: usize = batch
                    .drain(..)
                    .map(|c| c.command.output.text().map_or(0, str::len))
                    .sum();
                self.pending.fetch_sub(bytes, Ordering::Relaxed);
            }
            if let Some(signal) = barrier {
                let _ = signal.send(());
            }
        }
    }
}
