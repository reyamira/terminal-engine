//! Optional UniFFI experiment. Engine state stays on one dedicated owner thread.
//! Callbacks run synchronously on that thread and must return promptly.
mod owner;

use std::{
    sync::{Arc, Mutex, mpsc},
    thread::{self, ThreadId},
    time::Instant,
};
use terminal_engine::automation::{Cancel, owner::Owner};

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
    #[error("the session request queue is full")]
    Overloaded,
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
    /// Structured child reports. All strings are untrusted terminal data.
    pub intelligence_json: String,
    pub output_revision: u64,
    pub signal_revision: u64,
    pub synchronized_output: bool,
    pub synchronization_epoch: u64,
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
    owner: Owner<owner::Request>,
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
        Ok(Arc::new(Self {
            owner: owner::start(program, arguments, columns, rows, listener)?,
        }))
    }

    pub fn send(&self, bytes: Vec<u8>) -> Result<()> {
        self.request(|reply| owner::Request::Send(bytes, reply))
    }

    /// Reject stale observations before submitting any input.
    pub fn send_if_revisions(
        &self,
        bytes: Vec<u8>,
        frame: Option<u64>,
        output: Option<u64>,
        signal: Option<u64>,
    ) -> Result<()> {
        let guard = terminal_engine::automation::RevisionGuard {
            frame,
            output,
            signal,
        };
        self.request(|reply| owner::Request::SendConditional(bytes, guard, reply))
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
        if self.owner.is_current() {
            return Err(BindingError::ReentrantCall);
        }
        self.owner
            .shutdown()
            .map_err(|_| engine("owner thread panicked"))
    }
}

impl Session {
    fn request<T>(&self, request: impl FnOnce(Reply<T>) -> owner::Request) -> Result<T> {
        if self.owner.is_current() {
            return Err(BindingError::ReentrantCall);
        }
        let (reply, result) = mpsc::sync_channel(1);
        self.owner
            .send(request(reply))
            .map_err(|error| match error {
                mpsc::TrySendError::Full(_) => BindingError::Overloaded,
                mpsc::TrySendError::Disconnected(_) => BindingError::Closed,
            })?;
        result.recv().map_err(|_| BindingError::Closed)?
    }
}
