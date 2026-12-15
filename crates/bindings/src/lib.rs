//! Optional UniFFI experiment. Engine state stays on one dedicated owner thread.
//! Callbacks run synchronously on that thread and must return promptly.
mod owner;

use std::{
    sync::{Arc, Mutex, mpsc},
    thread::{self, JoinHandle, ThreadId},
    time::Instant,
};
use terminal_engine::{SchedulerWake, automation::Cancel};

uniffi::setup_scaffolding!();

type Result<T, E = BindingError> = std::result::Result<T, E>;
type Reply<T> = mpsc::SyncSender<Result<T>>;

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum BindingError {
    #[error("engine: {message}")]
    Engine { message: String },
    #[error("session is closed")]
    Closed,
    #[error("a wait is already active")]
    Busy,
    #[error("wait cancelled")]
    Cancelled,
    #[error("wait timed out")]
    TimedOut,
    #[error("session calls cannot re-enter an owner callback")]
    ReentrantCall,
}

fn engine(error: impl std::fmt::Display) -> BindingError {
    BindingError::Engine {
        message: error.to_string(),
    }
}

#[derive(uniffi::Record)]
pub struct Observation {
    pub text: String,
    pub revision: u64,
    pub columns: u32,
    pub rows: u32,
    pub alive: bool,
    pub output_drained: bool,
    pub exit_code: Option<i32>,
}

#[derive(uniffi::Enum)]
pub enum Event {
    Output { bytes: Vec<u8> },
    Resize { columns: u32, rows: u32 },
    Exit { code: i32 },
    Drained,
}

/// Raw output can contain secrets, including input echoed by the child.
#[uniffi::export(callback_interface)]
pub trait EventListener: Send + Sync {
    fn on_event(&self, sequence: u64, event: Event);
}

#[derive(uniffi::Record)]
pub struct Timing {
    pub iterations: u32,
    pub elapsed_ns: u64,
    pub revision: u64,
}

#[derive(uniffi::Object)]
pub struct WaitOperation {
    cancel: Cancel,
    result: Mutex<mpsc::Receiver<Result<Observation>>>,
    owner: ThreadId,
}

#[uniffi::export]
impl WaitOperation {
    /// Cancellation wakes the owner without acquiring engine state.
    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    /// Consume the result once. Call from a foreign thread, never a callback.
    pub fn result(&self) -> Result<Observation> {
        if thread::current().id() == self.owner {
            return Err(BindingError::ReentrantCall);
        }
        self.result
            .lock()
            .unwrap()
            .recv()
            .map_err(|_| BindingError::Closed)?
    }
}

impl Drop for WaitOperation {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

#[derive(uniffi::Object)]
pub struct Session {
    requests: mpsc::Sender<owner::Request>,
    wake: SchedulerWake,
    owner: ThreadId,
    worker: Mutex<Option<JoinHandle<()>>>,
}

#[uniffi::export]
impl Session {
    /// Launch a literal executable with arguments, without shell interpolation.
    #[uniffi::constructor]
    pub fn spawn(
        program: String,
        arguments: Vec<String>,
        columns: u32,
        rows: u32,
        listener: Option<Box<dyn EventListener>>,
    ) -> Result<Arc<Self>> {
        let (requests, receiver) = mpsc::channel();
        let (ready, started) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("terminal-binding-owner".into())
            .spawn(move || owner::run(program, arguments, columns, rows, listener, receiver, ready))
            .map_err(engine)?;
        let owner = worker.thread().id();
        match started.recv() {
            Ok(Ok(wake)) => Ok(Arc::new(Self {
                requests,
                wake,
                owner,
                worker: Mutex::new(Some(worker)),
            })),
            Ok(Err(error)) => {
                let _ = worker.join();
                Err(error)
            }
            Err(error) => {
                let _ = worker.join();
                Err(engine(error))
            }
        }
    }

    pub fn send(&self, bytes: Vec<u8>) -> Result<()> {
        self.request(|reply| owner::Request::Send(bytes, reply))
    }

    pub fn observe(&self) -> Result<Observation> {
        self.request(owner::Request::Observe)
    }

    pub fn resize(&self, columns: u32, rows: u32) -> Result<()> {
        self.request(|reply| owner::Request::Resize(columns, rows, reply))
    }

    pub fn wait_text(&self, text: String, timeout_ms: u32) -> Result<Arc<WaitOperation>> {
        self.request(|reply| owner::Request::WaitText(text, timeout_ms, reply))
    }

    /// Exit includes EOF: the final output remains available for observation.
    pub fn wait_exit(&self, timeout_ms: u32) -> Result<Arc<WaitOperation>> {
        self.request(|reply| owner::Request::WaitExit(timeout_ms, reply))
    }

    pub fn revision(&self) -> Result<u64> {
        self.request(owner::Request::Revision)
    }

    /// Same request/channel/owner path as Python revision(), without the FFI loop.
    pub fn benchmark_revision(&self, iterations: u32) -> Result<Timing> {
        let started = Instant::now();
        let mut revision = 0;
        for _ in 0..iterations {
            revision = self.revision()?;
        }
        Ok(Timing {
            iterations,
            elapsed_ns: started.elapsed().as_nanos() as u64,
            revision,
        })
    }

    /// Join the owner after it drops the scheduler and owned child transport.
    pub fn close(&self) -> Result<()> {
        if thread::current().id() == self.owner {
            return Err(BindingError::ReentrantCall);
        }
        let mut worker = self.worker.lock().unwrap();
        if let Some(worker) = worker.take() {
            let _ = self.request(owner::Request::Close);
            worker.join().map_err(|_| engine("owner thread panicked"))?;
        }
        Ok(())
    }
}

impl Session {
    fn request<T>(&self, request: impl FnOnce(Reply<T>) -> owner::Request) -> Result<T> {
        if thread::current().id() == self.owner {
            return Err(BindingError::ReentrantCall);
        }
        let (reply, result) = mpsc::sync_channel(1);
        self.requests
            .send(request(reply))
            .map_err(|_| BindingError::Closed)?;
        self.wake.wake();
        result.recv().map_err(|_| BindingError::Closed)?
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // Drop cannot report errors. Explicit close() joins and reports a panic.
        if thread::current().id() != self.owner {
            let _ = self.close();
        } else {
            let (reply, _) = mpsc::sync_channel(1);
            let _ = self.requests.send(owner::Request::Close(reply));
            self.wake.wake();
        }
    }
}
