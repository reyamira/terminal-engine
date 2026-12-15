//! Dedicated scheduler threads for hosts that exchange requests through a mailbox.
//!
//! The handler keeps host-specific replies and callbacks. This module owns thread
//! startup, request notification, scheduler service, deadline waits, and joining.

use crate::{Scheduler, SchedulerWake, SessionUpdate};
use std::{
    fmt, io,
    sync::{Mutex, mpsc},
    thread::{self, JoinHandle, ThreadId},
    time::Instant,
};

/// Host state constructed and destroyed on the scheduler thread; it need not be `Send`.
pub trait Handler: 'static {
    type Request: Send + 'static;

    fn scheduler(&mut self) -> &mut Scheduler;
    fn request(&mut self, request: Self::Request);

    /// Poll host waits after service and request dispatch, returning their next deadline.
    fn poll(&mut self, updates: &[SessionUpdate]) -> Option<Instant>;

    /// Finish host replies before scheduler and transport teardown.
    fn stopped(&mut self) {}
}

#[derive(Debug)]
pub enum StartError<E> {
    Thread(io::Error),
    Initialize(E),
    Stopped(mpsc::RecvError),
}

impl<E: fmt::Display> fmt::Display for StartError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Thread(error) => error.fmt(f),
            Self::Initialize(error) => error.fmt(f),
            Self::Stopped(error) => error.fmt(f),
        }
    }
}

impl<E: std::error::Error + 'static> std::error::Error for StartError<E> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(match self {
            Self::Thread(error) => error,
            Self::Initialize(error) => error,
            Self::Stopped(error) => error,
        })
    }
}

enum Message<R> {
    Request(R),
    Shutdown,
}

/// Thread-safe mailbox and lifetime owner for one scheduler thread.
/// Drop requests shutdown and joins, except when dropped inside an owner callback.
pub struct Owner<R: Send + 'static> {
    sender: mpsc::Sender<Message<R>>,
    wake: SchedulerWake,
    thread: ThreadId,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl<R: Send + 'static> Owner<R> {
    pub fn spawn<H, E>(
        name: &str,
        initialize: impl FnOnce() -> Result<H, E> + Send + 'static,
    ) -> Result<Self, StartError<E>>
    where
        H: Handler<Request = R>,
        E: Send + 'static,
    {
        let (sender, receiver) = mpsc::channel();
        let (ready, started) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name(name.into())
            .spawn(move || match initialize() {
                Ok(mut handler) => {
                    if ready.send(Ok(handler.scheduler().wake_handle())).is_ok() {
                        run(&mut handler, receiver);
                        handler.stopped();
                    }
                }
                Err(error) => {
                    let _ = ready.send(Err(error));
                }
            })
            .map_err(StartError::Thread)?;
        let thread = worker.thread().id();
        match started.recv() {
            Ok(Ok(wake)) => Ok(Self {
                sender,
                wake,
                thread,
                worker: Mutex::new(Some(worker)),
            }),
            result => {
                let _ = worker.join();
                Err(match result {
                    Ok(Err(error)) => StartError::Initialize(error),
                    Err(error) => StartError::Stopped(error),
                    Ok(Ok(_)) => unreachable!(),
                })
            }
        }
    }

    pub fn thread_id(&self) -> ThreadId {
        self.thread
    }

    pub fn is_current(&self) -> bool {
        thread::current().id() == self.thread
    }

    pub fn wake_handle(&self) -> SchedulerWake {
        self.wake.clone()
    }

    /// Publish the request before waking, so coalesced notifications cannot lose it.
    pub fn send(&self, request: R) -> Result<(), mpsc::SendError<R>> {
        self.sender
            .send(Message::Request(request))
            .map_err(|error| match error.0 {
                Message::Request(request) => mpsc::SendError(request),
                Message::Shutdown => unreachable!(),
            })?;
        self.wake.wake();
        Ok(())
    }

    /// Return after scheduler and child transport teardown. Owner callbacks cannot join.
    pub fn shutdown(&self) -> thread::Result<()> {
        if self.is_current() {
            self.stop();
            return Ok(());
        }
        let mut worker = self.worker.lock().unwrap();
        if let Some(worker) = worker.take() {
            self.stop();
            worker.join()
        } else {
            Ok(())
        }
    }

    fn stop(&self) {
        let _ = self.sender.send(Message::Shutdown);
        self.wake.wake();
    }
}

impl<R: Send + 'static> Drop for Owner<R> {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

fn run<H: Handler>(handler: &mut H, receiver: mpsc::Receiver<Message<H::Request>>) {
    loop {
        let updates = handler.scheduler().service();
        // A busy mailbox must not starve terminal output or wait deadlines.
        let mut drained = false;
        for _ in 0..64 {
            match receiver.try_recv() {
                Ok(Message::Request(request)) => handler.request(request),
                Ok(Message::Shutdown) | Err(mpsc::TryRecvError::Disconnected) => return,
                Err(mpsc::TryRecvError::Empty) => {
                    drained = true;
                    break;
                }
            }
        }
        let deadline = handler.poll(&updates);
        if drained {
            handler.scheduler().wait_until(deadline);
        }
    }
}
