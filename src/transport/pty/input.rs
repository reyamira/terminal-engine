use super::Notification;
use crate::session::transport::{
    Account, Kind, TransportBudget, TransportDiagnostics, TransportLimits, Wake,
};
use std::{
    io::{self, Read},
    ops::{Deref, DerefMut},
    os::fd::{AsFd, BorrowedFd},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

const CHUNK_BYTES: usize = 64 * 1024;

mod spool;
use spool::Queue;

struct Shared {
    queue: Mutex<Queue>,
    account: Mutex<Account>,
    error: Mutex<Option<crate::Error>>,
    closed: AtomicBool,
    accepted: AtomicU64,
    delivered: AtomicU64,
    waiting: AtomicBool,
    wake: Notification,
    capacity_wake: Mutex<Option<Wake>>,
}

struct QueueGuard<'a> {
    queue: Option<MutexGuard<'a, Queue>>,
    shared: &'a Shared,
}
impl Deref for QueueGuard<'_> {
    type Target = Queue;
    fn deref(&self) -> &Queue {
        self.queue.as_ref().unwrap()
    }
}
impl DerefMut for QueueGuard<'_> {
    fn deref_mut(&mut self) -> &mut Queue {
        self.queue.as_mut().unwrap()
    }
}
impl Drop for QueueGuard<'_> {
    fn drop(&mut self) {
        drop(self.queue.take());
        // Check after unlocking: close may have failed to acquire the queue
        // immediately before this guard released it.
        if self.shared.closed.load(Ordering::Acquire) {
            self.shared.clear_closed_spool();
        }
        if self.shared.waiting.swap(false, Ordering::AcqRel) {
            self.shared.wake.notify();
        }
    }
}

fn capacity_error() -> io::Error {
    io::Error::new(
        io::ErrorKind::WouldBlock,
        "PTY input admission capacity exceeded; no bytes admitted",
    )
}

impl Shared {
    fn lock(&self) -> io::Result<QueueGuard<'_>> {
        Ok(QueueGuard {
            queue: Some(
                self.queue
                    .lock()
                    .map_err(|_| io::Error::other("PTY is closed"))?,
            ),
            shared: self,
        })
    }
    fn try_lock(&self) -> io::Result<QueueGuard<'_>> {
        self.waiting.store(true, Ordering::Release);
        match self.queue.try_lock() {
            Ok(queue) => {
                self.waiting.store(false, Ordering::Release);
                Ok(QueueGuard {
                    queue: Some(queue),
                    shared: self,
                })
            }
            Err(std::sync::TryLockError::WouldBlock) => Err(io::ErrorKind::WouldBlock.into()),
            Err(std::sync::TryLockError::Poisoned(_)) => Err(io::Error::other("PTY is closed")),
        }
    }
    fn close(&self) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            let account = self.account.lock().unwrap();
            let usage = account.local.diagnostics();
            account.release(Kind::Input, usage.input_bytes);
            let account_wake = account.wakes(Kind::Input);
            drop(account);
            account_wake();
            self.clear_closed_spool();
            self.wake.notify();
        }
    }

    fn fail(&self, error: &io::Error) {
        *self.error.lock().unwrap_or_else(|error| error.into_inner()) = Some(crate::Error::new(
            crate::ErrorKind::Io(error.kind()),
            error.to_string(),
        ));
        self.close();
    }

    fn clear_closed_spool(&self) {
        // A busy producer can be inside a user reader. Its guard retries on drop.
        let Ok(mut queue) = self.queue.try_lock() else {
            return;
        };
        queue.clear();
        drop(queue);
        let account = self.account.lock().unwrap();
        let bytes = account.local.diagnostics().input_spool_bytes;
        if bytes == 0 {
            return;
        }
        account.release(Kind::Spool, bytes);
        let wake = account.wakes(Kind::Spool);
        drop(account);
        wake();
    }

    fn reserve(&self, bytes: u64) -> io::Result<()> {
        let account = self.account.lock().unwrap();
        if self.closed.load(Ordering::Acquire) {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "PTY is closed"));
        }
        if !account.reserve(Kind::Input, bytes) {
            return Err(capacity_error());
        }
        if !account.reserve(Kind::Spool, bytes) {
            account.release(Kind::Input, bytes);
            return Err(capacity_error());
        }
        Ok(())
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        let account = self.account.get_mut().unwrap();
        let usage = account.local.diagnostics();
        account.release(Kind::Input, usage.input_bytes);
        account.release(Kind::Spool, usage.input_spool_bytes);
        account.wakes(Kind::Input)();
    }
}

#[derive(Clone)]
pub struct Input {
    shared: Arc<Shared>,
}

impl Input {
    #[cfg(test)]
    pub fn submit(&self, bytes: &[u8]) -> io::Result<()> {
        self.submit_receipt(bytes).map(|_| ())
    }
    pub fn submit_reader(&self, reader: &mut impl Read) -> io::Result<()> {
        self.submit_reader_receipt(reader).map(|_| ())
    }

    pub(crate) fn submit_receipt(&self, bytes: &[u8]) -> io::Result<(u64, u64)> {
        self.append(&mut io::empty(), Some(bytes), |_| {})
    }
    pub(crate) fn submit_reader_receipt(&self, reader: &mut impl Read) -> io::Result<(u64, u64)> {
        self.append(reader, None, |_| {})
    }

    pub(crate) fn submit_reader_receipt_observed(
        &self,
        reader: &mut impl Read,
        observe: impl FnOnce(&mut dyn Read),
    ) -> io::Result<(u64, u64)> {
        self.append(reader, None, observe)
    }

    fn append(
        &self,
        reader: &mut impl Read,
        known: Option<&[u8]>,
        observe: impl FnOnce(&mut dyn Read),
    ) -> io::Result<(u64, u64)> {
        let mut queue = self.shared.lock()?;
        if self.shared.closed.load(Ordering::Acquire) {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "PTY is closed"));
        }
        let checkpoint = queue.checkpoint();
        let was_empty = queue.len() == 0;
        let mut reserved = 0u64;
        let result = (|| {
            if let Some(bytes) = known {
                self.shared.reserve(bytes.len() as u64)?;
                reserved = bytes.len() as u64;
                queue.append(bytes)?;
            } else {
                let mut buffer = [0; CHUNK_BYTES];
                loop {
                    let available = {
                        let account = self.shared.account.lock().unwrap();
                        account
                            .available(Kind::Input)
                            .min(account.available(Kind::Spool))
                    };
                    // One extra byte detects overflow without consuming an unbounded reader.
                    let count = reader.read(
                        &mut buffer[..CHUNK_BYTES
                            .min(available.saturating_add(1).min(usize::MAX as u64) as usize)],
                    )?;
                    if count == 0 {
                        break;
                    }
                    self.shared.reserve(count as u64)?;
                    reserved += count as u64;
                    queue.append(&buffer[..count])?;
                }
            }
            let account = self.shared.account.lock().unwrap();
            if self.shared.closed.load(Ordering::Acquire) {
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, "PTY is closed"));
            }
            let accepted = self.shared.accepted.load(Ordering::Acquire);
            let end = accepted
                .checked_add(reserved)
                .ok_or_else(|| io::Error::other("PTY input receipt overflow"))?;
            if reserved != 0 && was_empty {
                self.shared.wake.try_notify()?;
            }
            self.shared.accepted.store(end, Ordering::Release);
            drop(account);
            Ok((accepted, end))
        })();
        match result {
            Err(error) => {
                let truncate = queue.rollback(checkpoint);
                let account = self.shared.account.lock().unwrap();
                if !self.shared.closed.load(Ordering::Acquire) {
                    account.release(Kind::Input, reserved);
                    if truncate.is_ok() {
                        account.release(Kind::Spool, reserved);
                    }
                }
                let wake = account.wakes(Kind::Input);
                drop(account);
                if let Err(error) = &truncate {
                    self.shared.fail(error);
                }
                drop(queue);
                wake();
                truncate?;
                Err(error)
            }
            Ok(receipt) => {
                let mut reader = queue.staged_reader(&checkpoint, reserved);
                observe(&mut reader);
                Ok(receipt)
            }
        }
    }

    pub(crate) fn diagnostics(&self) -> TransportDiagnostics {
        let account = self.shared.account.lock().unwrap();
        TransportDiagnostics {
            usage: account.local.diagnostics(),
            limits: account.local.limits(),
            aggregate_usage: account.aggregate.as_ref().map(TransportBudget::diagnostics),
            aggregate_limits: account.aggregate.as_ref().map(TransportBudget::limits),
            accepted_input_bytes: self.shared.accepted.load(Ordering::Acquire),
            delivered_input_bytes: self.shared.delivered.load(Ordering::Acquire),
            input_closed: self.shared.closed.load(Ordering::Acquire),
            received_output_bytes: 0,
            applied_output_bytes: 0,
        }
    }
    pub(crate) fn set_limits(&self, limits: TransportLimits) {
        let budget = self.shared.account.lock().unwrap().local.clone();
        budget.set_limits(limits);
    }
    #[cfg(test)]
    pub(crate) fn set_budget(&self, budget: TransportBudget) -> io::Result<()> {
        self.set_budget_with(budget, || Ok(()))
    }
    pub(crate) fn set_budget_with<T>(
        &self,
        budget: TransportBudget,
        configure: impl FnOnce() -> io::Result<T>,
    ) -> io::Result<T> {
        let mut account = self.shared.account.lock().unwrap();
        let usage = account.local.diagnostics();
        if usage.input_bytes != 0 || usage.input_spool_bytes != 0 {
            return Err(io::Error::other("cannot replace an active input budget"));
        }
        let configured = configure()?;
        if let Some(wake) = &*self.shared.capacity_wake.lock().unwrap() {
            budget.register(wake, Kind::Input);
        }
        account.aggregate = Some(budget);
        Ok(configured)
    }
    pub(crate) fn set_waker(&self, wake: Wake) {
        let account = self.shared.account.lock().unwrap();
        account.local.register(&wake, Kind::Input);
        if let Some(budget) = &account.aggregate {
            budget.register(&wake, Kind::Input);
        }
        *self.shared.capacity_wake.lock().unwrap() = Some(wake.clone());
        drop(account);
        if self.shared.accepted.load(Ordering::Acquire) != 0
            || self.shared.closed.load(Ordering::Acquire)
        {
            wake();
        }
    }
    pub(crate) fn is_closed(&self) -> bool {
        self.shared.closed.load(Ordering::Acquire)
    }
    pub(super) fn check_error(&self) -> crate::Result<()> {
        match &*self
            .shared
            .error
            .lock()
            .map_err(|_| "PTY input error lock failed")?
        {
            Some(error) => Err(error.clone()),
            None => Ok(()),
        }
    }
    pub(super) fn close(&self) {
        self.shared.close();
        self.shared.wake.notify();
    }
}

pub(crate) struct Consumer {
    shared: Arc<Shared>,
    spare: Option<Vec<u8>>,
}
impl Consumer {
    pub(super) fn close(&self) {
        self.shared.close();
    }
    pub(super) fn fail(&mut self, error: io::Error) {
        *self
            .shared
            .error
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(error.into());
        self.shared.close();
    }
    pub(super) fn delivered(&self, bytes: usize) {
        self.shared
            .delivered
            .fetch_add(bytes as u64, Ordering::AcqRel);
        let account = self.shared.account.lock().unwrap();
        if !self.shared.closed.load(Ordering::Acquire) {
            account.release(Kind::Input, bytes as u64);
        }
        let wake = account.wakes(Kind::Input);
        drop(account);
        wake();
    }
    pub(crate) fn next_chunk(&mut self) -> io::Result<Option<Vec<u8>>> {
        if self.shared.closed.load(Ordering::Acquire) {
            return Ok(None);
        }
        let mut queue = self.shared.try_lock()?;
        let account = self.shared.account.lock().unwrap();
        if self.shared.closed.load(Ordering::Acquire) {
            return Ok(None);
        }
        let available = queue.len();
        if available == 0 {
            return Ok(None);
        }
        let count = available.min(CHUNK_BYTES as u64) as usize;
        let mut chunk = self.spare.take().unwrap_or_default();
        chunk.try_reserve_exact(count).map_err(io::Error::other)?;
        chunk.resize(count, 0);
        queue.reader(count as u64).read_exact(&mut chunk)?;
        let reclaimed = queue.consume(count as u64);
        if reclaimed != 0 {
            account.release(Kind::Spool, reclaimed);
            let wake = account.wakes(Kind::Spool);
            drop(account);
            drop(queue);
            wake();
        }
        Ok(Some(chunk))
    }
    pub(super) fn recycle(&mut self, mut chunk: Vec<u8>) {
        chunk.clear();
        self.spare = Some(chunk);
    }
    pub(super) fn drain_notification(&self) -> io::Result<()> {
        self.shared.wake.drain()
    }
}
impl AsFd for Consumer {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.shared.wake.as_fd()
    }
}
impl Drop for Consumer {
    fn drop(&mut self) {
        self.shared.close();
    }
}

pub(crate) fn channel() -> io::Result<(Input, Consumer)> {
    let shared = Arc::new(Shared {
        queue: Mutex::new(Queue::default()),
        account: Mutex::new(Account::default()),
        error: Mutex::new(None),
        closed: AtomicBool::new(false),
        accepted: AtomicU64::new(0),
        delivered: AtomicU64::new(0),
        waiting: AtomicBool::new(false),
        wake: Notification::new()?,
        capacity_wake: Mutex::new(None),
    });
    Ok((
        Input {
            shared: shared.clone(),
        },
        Consumer {
            shared,
            spare: None,
        },
    ))
}

#[cfg(test)]
mod tests;
