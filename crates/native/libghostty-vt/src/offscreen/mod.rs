//! Experimental, thread-affine Linux x86_64 GNU EGL/OpenGL rendering.
//! GPU rendering borrows a public Terminal and RenderState, not a frame DTO.
//!
//! The caller owns I/O, policy, and Kitty animation time. Call
//! `terminal.kitty_graphics()?.tick_animation(now_ms)` with a monotonic clock,
//! and schedule its returned absolute millisecond deadline on that same clock.
//! Tick animations even when hidden if the terminal must continue advancing.
//! Feed VT input before rendering. Pass an activity revision that changes for
//! input/output and user actions, but not image animation ticks. The renderer
//! owns cursor blink and bounded mode-2026 holds; combine `next_deadline()`
//! with the Kitty deadline and I/O wakes. Rendering does not advance animation.
//!
//! The feature builds VT and renderer together. It cannot attach an unrelated
//! system VT library. GPU objects stay on their owner thread; external EGL
//! handles require the explicit unsafe lifetime/share-group contract.

mod dmabuf;
mod error;
mod ffi;
mod frame;
mod host;
mod options;
mod renderer;

pub use dmabuf::{
    GpuDmabuf, GpuDmabufLease, GpuDmabufPool, GpuDmabufStats, GpuPendingDmabuf, GpuPendingSnapshot,
};
pub use error::{GpuError, GpuErrorKind};
pub use frame::{GpuFrame, GpuFrameInfo, GpuPixels};
pub use host::{GpuDeviceState, GpuEglContext, GpuHost};
pub use options::{GpuAppearance, GpuColor, GpuFontOptions};
pub use renderer::{
    GpuImeRect, GpuMetrics, GpuRenderLimits, GpuRenderer, GpuStats, GpuSynchronizedOutput,
};

type Result<T, E = GpuError> = std::result::Result<T, E>;

/// Whether the terminal's effective native mode reports motion without a button.
/// This reads the same tracking state as the encoder, without changing its history.
pub fn mouse_motion_tracking(terminal: &crate::Terminal<'_, '_>) -> Result<bool> {
    let mut enabled = false;
    // SAFETY: The terminal owns the canonical native handle through this synchronous read.
    if unsafe { ffi::gizmo_terminal_mouse_motion_tracking(terminal.inner.as_raw(), &mut enabled) }
        != 0
    {
        return Err(ffi::native_error(
            "cannot query effective mouse motion tracking",
        ));
    }
    Ok(enabled)
}
