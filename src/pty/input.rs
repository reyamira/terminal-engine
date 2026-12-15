use super::Notification;
use crate::session::transport::{
    Account, Kind, TransportBudget, TransportDiagnostics, TransportLimits, Wake,
};
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    ops::{Deref, DerefMut},
    os::{
        fd::{AsFd, BorrowedFd},
        unix::fs::FileExt,
    },
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

const CHUNK_BYTES: usize = 64 * 1024;

struct Queue {
    spool: File,
    read_offset: u64,
    write_offset: u64,
}

impl Queue {
    fn reclaim_consumed(&mut self, bounded: bool) -> io::Result<()> {
        let unread = self.write_offset - self.read_offset;
        if self.read_offset == 0
            || (!bounded && (self.read_offset < unread || self.read_offset < CHUNK_BYTES as u64))
        {
            return Ok(());
        }
        let mut buffer = [0; CHUNK_BYTES];
        let mut copied = 0;
        while copied < unread {
            let count = (unread - copied).min(CHUNK_BYTES as u64) as usize;
            self.spool
                .read_exact_at(&mut buffer[..count], self.read_offset + copied)?;
            self.spool.write_all_at(&buffer[..count], copied)?;
            copied += count as u64;
        }
        self.spool.set_len(unread)?;
        self.read_offset = 0;
        self.write_offset = unread;
        Ok(())
    }
}

struct SpoolReader<'a> {
    file: &'a File,
    offset: u64,
    remaining: u64,
}
impl Read for SpoolReader<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let allowed = self.remaining.min(buffer.len() as u64) as usize;
        if allowed == 0 {
            return Ok(0);
        }
        let count = self.file.read_at(&mut buffer[..allowed], self.offset)?;
        if count == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.offset += count as u64;
        self.remaining -= count as u64;
        Ok(count)
    }
}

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
        let cleared = self.shared.closed.load(Ordering::Acquire)
            && self.queue.as_mut().unwrap().spool.set_len(0).is_ok();
        drop(self.queue.take());
        if cleared {
            self.shared.release_spool();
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
            let account_wake = account.wakes();
            drop(account);
            account_wake();
            let cleared = self
                .queue
                .try_lock()
                .is_ok_and(|queue| queue.spool.set_len(0).is_ok());
            if cleared {
                self.release_spool();
            }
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

    fn release_spool(&self) {
        let account = self.account.lock().unwrap();
        let bytes = account.local.diagnostics().input_spool_bytes;
        account.release(Kind::Spool, bytes);
        let wake = account.wakes();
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
        account.wakes()();
    }
}

#[derive(Clone)]
pub struct Input {
    shared: Arc<Shared>,
}

impl Input {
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
        let bounded = {
            let account = self.shared.account.lock().unwrap();
            account.local.limits().input_spool_bytes.is_some()
                || account
                    .aggregate
                    .as_ref()
                    .is_some_and(|budget| budget.limits().input_spool_bytes.is_some())
        };
        if let Err(error) = queue.reclaim_consumed(bounded) {
            self.shared.fail(&error);
            return Err(error);
        }
        let start = queue.write_offset;
        queue.spool.seek(SeekFrom::Start(start))?;
        let mut reserved = 0u64;
        let result = (|| {
            if let Some(bytes) = known {
                self.shared.reserve(bytes.len() as u64)?;
                reserved = bytes.len() as u64;
                queue.spool.write_all(bytes)?;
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
                    queue.spool.write_all(&buffer[..count])?;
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
            let spool_end = start
                .checked_add(reserved)
                .ok_or_else(|| io::Error::other("PTY input offset overflow"))?;
            if reserved != 0 && start == queue.read_offset {
                self.shared.wake.try_notify()?;
            }
            queue.write_offset = spool_end;
            self.shared.accepted.store(end, Ordering::Release);
            drop(account);
            Ok((accepted, end))
        })();
        match result {
            Err(error) => {
                let truncate = queue.spool.set_len(start);
                let account = self.shared.account.lock().unwrap();
                if !self.shared.closed.load(Ordering::Acquire) {
                    account.release(Kind::Input, reserved);
                    if truncate.is_ok() {
                        account.release(Kind::Spool, reserved);
                    }
                }
                let wake = account.wakes();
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
                let mut reader = SpoolReader {
                    file: &queue.spool,
                    offset: start,
                    remaining: reserved,
                };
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
            budget.register(wake);
        }
        account.aggregate = Some(budget);
        Ok(configured)
    }
    pub(crate) fn set_waker(&self, wake: Wake) {
        let account = self.shared.account.lock().unwrap();
        account.local.register(&wake);
        if let Some(budget) = &account.aggregate {
            budget.register(&wake);
        }
        *self.shared.capacity_wake.lock().unwrap() = Some(wake.clone());
        drop(account);
        if self.shared.accepted.load(Ordering::Acquire) != 0
            || self.shared.closed.load(Ordering::Acquire)
        {
            wake();
        }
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
        let wake = account.wakes();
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
        let available = queue.write_offset - queue.read_offset;
        if available == 0 {
            return Ok(None);
        }
        let count = available.min(CHUNK_BYTES as u64) as usize;
        let mut chunk = self.spare.take().unwrap_or_default();
        chunk.try_reserve_exact(count).map_err(io::Error::other)?;
        chunk.resize(count, 0);
        queue.spool.read_exact_at(&mut chunk, queue.read_offset)?;
        let consumed = queue.read_offset + count as u64;
        if consumed == queue.write_offset {
            queue.spool.set_len(0)?;
            queue.read_offset = 0;
            queue.write_offset = 0;
        } else {
            queue.read_offset = consumed;
        }
        account.release(Kind::Spool, count as u64);
        let wake = account.wakes();
        drop(account);
        drop(queue);
        wake();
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
        queue: Mutex::new(Queue {
            spool: crate::session::temporary_file()?,
            read_offset: 0,
            write_offset: 0,
        }),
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
