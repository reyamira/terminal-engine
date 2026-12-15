#![doc = include_str!("../README.md")]
//! Single-owner Ghostty sessions with built-in terminal intelligence.
//! Use an owned PTY, attach an existing host transport, or replay bytes without a process.
//! Terminal reports and snapshot contents are data, not authorization.
//!
//! ```
//! use terminal_engine::{Session, SessionOptions};
//! let mut session = Session::replay(SessionOptions::default())?;
//! session.feed(b"build finished\x1b]133;D;7\x07")?;
//! assert_eq!(session.intelligence().last_command.unwrap().exit_code, Some(7));
//! let mut observer = session.view()?;
//! assert_eq!(observer.search("finished", None)?.total_matches, 1);
//! # Ok::<(), String>(())
//! ```

mod images;
mod input;
mod intelligence;
mod model;
mod pty;
mod scheduler;
mod session;
mod shell;
mod transport;
mod vt;

pub use intelligence::*;
pub use libghostty_vt::unicode;
pub use model::*;
pub use pty::ForegroundProcess;
pub use scheduler::{Scheduler, SchedulerConfig, SchedulerWake, SessionUpdate};
pub use session::view::View;
pub use session::{Session, validate_size};
pub use transport::{HostTransport, PtySize};

pub type Result<T, E = String> = std::result::Result<T, E>;

/// Local host policy for opt-in program resumption. Reports are never VT events.
pub trait ResumeHandler {
    fn token(&self) -> &str;
    fn report(&mut self, shell_pid: u32, foreground_pid: Option<u32>, osc: u16, body: &[u8]);
    fn close(&mut self);
}

/// A reviewed native executable, pinned by its open file, with literal arguments.
pub struct ResumeProgram {
    pub executable: std::fs::File,
    pub argv: Vec<String>,
    pub cwd: std::path::PathBuf,
}

#[cfg(feature = "gpu-experiment")]
pub use libghostty_vt::offscreen::{
    GpuAppearance, GpuColor, GpuDeviceState, GpuDmabuf, GpuDmabufLease, GpuDmabufPool,
    GpuDmabufStats, GpuEglContext, GpuFontOptions, GpuFrame, GpuFrameInfo, GpuHost, GpuImeRect,
    GpuMetrics, GpuPendingDmabuf, GpuPendingSnapshot, GpuPixels, GpuRenderLimits, GpuRenderer,
    GpuStats, GpuSynchronizedOutput,
};

#[cfg(feature = "gpu-experiment")]
mod egl;
#[cfg(feature = "gpu-experiment")]
pub mod gpu;
#[cfg(feature = "gpu-experiment")]
pub use egl::Device as EglDevice;
