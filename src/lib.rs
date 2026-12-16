#![doc = include_str!("../README.md")]
//! Single-owner Ghostty sessions with built-in terminal intelligence.
//! Use an owned PTY, attach an existing host transport, or replay bytes without a process.
//! Terminal reports and snapshot contents are data, not authorization.
//!
//! ```
//! # #[cfg(feature = "session")] {
//! use terminal_engine::{Session, SessionOptions};
//! let mut session = Session::replay(SessionOptions::default())?;
//! session.feed(b"build finished\x1b]133;D;7\x07")?;
//! assert_eq!(session.intelligence().last_command.unwrap().exit_code, Some(7));
//! let mut observer = session.view()?;
//! assert_eq!(observer.search("finished", None)?.total_matches, 1);
//! # }
//! # Ok::<(), terminal_engine::Error>(())
//! ```

#[cfg(feature = "accessibility")]
pub mod accessibility;
#[cfg(feature = "automation")]
pub mod automation;
#[cfg(feature = "session")]
mod delta;
mod error;
#[cfg(feature = "render-cpu")]
pub mod headless;
#[cfg(feature = "session")]
mod images;
#[cfg(feature = "session")]
mod input;
mod intelligence;
#[cfg(feature = "session")]
mod model;
#[cfg(feature = "persistence")]
pub mod persistence;
#[cfg(feature = "pty")]
mod pty;
#[cfg(feature = "recognition")]
pub mod recognition;
#[cfg(feature = "recording")]
pub mod recording;
#[cfg(feature = "pty")]
pub mod remote;
#[cfg(any(feature = "render-cpu", feature = "render-gpu"))]
mod render_core;
#[cfg(feature = "render-cpu")]
pub mod rendering;
#[cfg(feature = "session")]
mod scheduler;
#[cfg(feature = "session")]
mod session;
#[cfg(feature = "pty")]
mod shell;
#[cfg(feature = "session")]
pub mod stream;
#[cfg(feature = "session")]
mod termination;
#[cfg(feature = "session")]
pub use termination::ProcessTermination;
#[cfg(feature = "session")]
pub mod transport;
#[cfg(feature = "session")]
mod vt;
#[cfg(feature = "render-gpu")]
pub mod wgpu_renderer;

#[cfg(feature = "session")]
pub use delta::*;
pub use error::{Error, ErrorKind};
pub use intelligence::*;
#[cfg(feature = "session")]
pub use libghostty_vt::unicode;
#[cfg(feature = "session")]
pub use model::*;
/// Linux Vulkan DMA-BUF pools, explicit fences and trusted Unix socket transport.
#[cfg(all(target_os = "linux", feature = "vulkan-interop"))]
pub use render_interop as dmabuf;
#[cfg(feature = "session")]
pub use scheduler::{
    Scheduler, SchedulerConfig, SchedulerWake, ServiceBudget, SessionService, SessionUpdate,
};
/// Shared budgets, per-session limits and diagnostic reports.
#[cfg(feature = "session")]
pub mod resources {
    pub use crate::scheduler::{
        HostMemoryPressure, ResourcePolicy as Policy, SchedulerDiagnostics, ServiceStatistics,
        SessionResourceDiagnostics,
    };
    pub use crate::session::resources::*;
}
#[cfg(feature = "session")]
pub use session::transport::*;
#[cfg(feature = "session")]
pub use session::view::{
    ReviewCell, ReviewPoint, ReviewRow, ReviewSearch, ReviewSearchProgress, ReviewSelection,
    ReviewSnapshot, View,
};
#[cfg(feature = "session")]
pub use session::{CheckpointContinuation, Session, validate_size};
#[cfg(feature = "session")]
pub use session::{ShutdownOptions, ShutdownOutcome};
#[cfg(feature = "session")]
pub use transport::{HostTransport, PtySize};

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// The local foreground group leader, not the identity of a remote or nested program.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ForegroundProcess {
    pub process_group: u32,
    pub name: String,
}

/// Local host policy for opt-in program resumption. Reports are never VT events.
#[cfg(feature = "pty")]
pub trait ResumeHandler {
    fn token(&self) -> &str;
    fn report(&mut self, shell_pid: u32, foreground_pid: Option<u32>, osc: u16, body: &[u8]);
    fn close(&mut self);
}

/// A reviewed native executable, pinned by its open file, with literal arguments.
#[cfg(feature = "pty")]
pub struct ResumeProgram {
    pub executable: std::fs::File,
    pub argv: Vec<String>,
    pub cwd: std::path::PathBuf,
}

#[cfg(feature = "native-offscreen")]
pub use libghostty_vt::offscreen::{
    GpuAppearance, GpuColor, GpuDeviceState, GpuDmabuf, GpuDmabufLease, GpuDmabufPool,
    GpuDmabufStats, GpuEglContext, GpuFontOptions, GpuFrame, GpuFrameInfo, GpuHost, GpuImeRect,
    GpuMetrics, GpuPendingDmabuf, GpuPendingSnapshot, GpuPixels, GpuRenderLimits, GpuRenderer,
    GpuStats, GpuSynchronizedOutput,
};

#[cfg(feature = "native-offscreen")]
mod egl;
#[cfg(feature = "native-offscreen")]
pub mod gpu;
#[cfg(feature = "native-offscreen")]
pub use egl::Device as EglDevice;
