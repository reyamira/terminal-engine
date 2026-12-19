#![cfg_attr(docsrs, feature(doc_cfg))]
#![cfg_attr(any(feature = "session", not(doctest)), doc = include_str!("../README.md"))]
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

#[cfg(feature = "automation")]
pub mod automation;
#[cfg(feature = "document")]
pub mod document;
mod error;
#[cfg(any(
    feature = "render-cpu",
    feature = "render-gpu",
    feature = "native-offscreen"
))]
mod graphics;
mod intelligence;
#[cfg(feature = "session")]
pub mod interaction;
#[cfg(feature = "interchange")]
pub mod interchange;
#[cfg(feature = "session")]
mod model;
#[cfg(feature = "session")]
pub mod observability;
#[cfg(any(
    feature = "accessibility",
    feature = "recognition",
    feature = "recording"
))]
mod observation;
#[cfg(feature = "persistence")]
pub mod persistence;
#[cfg(feature = "session")]
mod runtime;
#[cfg(feature = "session")]
mod terminal;
#[cfg(feature = "session")]
pub mod transport;
#[cfg(feature = "winit")]
pub mod winit_adapter;

#[cfg(any(feature = "render-cpu", feature = "render-gpu"))]
use graphics::render_core;
#[cfg(feature = "render-gpu")]
pub use graphics::wgpu_renderer;
#[cfg(feature = "render-cpu")]
pub use graphics::{headless, rendering};
#[cfg(feature = "accessibility")]
pub use observation::accessibility;
#[cfg(feature = "recognition")]
pub use observation::recognition;
#[cfg(feature = "recording")]
pub use observation::recording;
#[cfg(feature = "session")]
pub use runtime::attachment;
#[cfg(feature = "session")]
use runtime::{scheduler, session, termination};
#[cfg(feature = "session")]
use terminal::{delta, images, input, vt};
#[cfg(feature = "session")]
pub use termination::ProcessTermination;
#[cfg(feature = "pty")]
use transport::pty;
#[cfg(feature = "pty")]
pub use transport::remote;
#[cfg(feature = "session")]
pub use transport::stream;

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
    PresentationSchedule, Scheduler, SchedulerConfig, SchedulerShutdown, SchedulerShutdownStatus,
    SchedulerWake, ServiceBudget, SessionService, SessionUpdate,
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
pub use resources::{PtyDiagnostics, SessionDiagnostics, SessionWork, WorkerKind};
#[cfg(feature = "session")]
pub use session::transport::*;
#[cfg(feature = "session")]
pub use session::view::{
    ImageDecodeStats, ReviewCell, ReviewPoint, ReviewRow, ReviewSearch, ReviewSearchProgress,
    ReviewSelection, ReviewSnapshot, View,
};
#[cfg(feature = "session")]
pub use session::{AcquiredImage, ImageTransfer};
#[cfg(feature = "session")]
pub use session::{CheckpointContinuation, CheckpointContinuationLimits, Session};
#[cfg(feature = "session")]
pub use session::{ShutdownOptions, ShutdownOutcome, ShutdownSignalMode};
#[cfg(feature = "session")]
pub use transport::{HostTransport, PtySize};

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Source of terminal activity, also available to pure Rust intelligence consumers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SessionMode {
    Owned,
    Attached,
    Replay,
}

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

/// Native Ghostty EGL renderer. For a caller-owned WGPU device, use
/// `wgpu_renderer::GpuRenderer` with `render-gpu` instead.
#[cfg(feature = "native-offscreen")]
pub use libghostty_vt::offscreen::GpuRenderer as NativeGpuRenderer;
#[cfg(feature = "native-offscreen")]
pub use libghostty_vt::offscreen::{
    GpuAppearance, GpuColor, GpuDeviceState, GpuDmabuf, GpuDmabufLease, GpuDmabufPool,
    GpuDmabufStats, GpuEglContext, GpuError, GpuErrorKind, GpuFontOptions, GpuFrame, GpuFrameInfo,
    GpuHost, GpuImeRect, GpuMetrics, GpuPendingDmabuf, GpuPendingSnapshot, GpuPixels,
    GpuRenderLimits, GpuStats, GpuSynchronizedOutput,
};

#[cfg(feature = "native-offscreen")]
pub use gpu::egl::Device as EglDevice;
#[cfg(feature = "native-offscreen")]
pub use graphics::gpu;
