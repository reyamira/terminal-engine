//! Private native ABI records, operations, and thread-local error text.

use super::{
    GpuDeviceState, GpuEglContext, GpuFrameInfo, GpuImeRect, GpuMetrics, GpuRenderLimits, GpuStats,
};
use std::ffi::{CStr, c_char, c_void};

/// Readback-specific readiness status; no GPU fault occurred.
pub(super) const READBACK_NO_FRAME: u32 = 2;

#[repr(C)]
pub(super) struct NativeAppearance {
    pub(super) background_opacity: f64,
    pub(super) cursor_opacity: f64,
    pub(super) minimum_contrast: f32,
    pub(super) background_opacity_cells: u32,
    pub(super) selection_foreground: u32,
    pub(super) selection_background: u32,
    pub(super) search_foreground: u32,
    pub(super) search_background: u32,
    pub(super) search_selected_foreground: u32,
    pub(super) search_selected_background: u32,
}
#[repr(C)]
#[derive(Default)]
pub(super) struct NativePixels {
    pub(super) data: *const u8,
    pub(super) len: usize,
    pub(super) width: u32,
    pub(super) height: u32,
}
#[repr(C)]
#[derive(Default)]
pub(super) struct NativeHold {
    pub(super) epoch: u64,
    pub(super) elapsed_ns: u64,
}
#[repr(C)]
pub(super) struct NativeDmabuf {
    pub(super) fd: i32,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) stride: u32,
    pub(super) offset: u32,
    pub(super) fourcc: u32,
    pub(super) modifier: u64,
    pub(super) fence: i32,
}
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct NativeExportStats {
    pub(super) allocations: u64,
    pub(super) reuses: u64,
    pub(super) submissions: u64,
    pub(super) allocated_bytes: u64,
    pub(super) peak_bytes: u64,
    pub(super) reuse_polls: u64,
}

unsafe extern "C" {
    fn gizmo_gpu_error_kind() -> u32;
    pub(super) fn gizmo_gpu_new(
        family: *const c_char,
        points: f32,
        dpi_x: u32,
        dpi_y: u32,
        external: *const GpuEglContext,
        group: u64,
        out: *mut *mut c_void,
        metrics: *mut GpuMetrics,
    ) -> u32;
    pub(super) fn gizmo_gpu_baseline(context: *const c_void) -> u32;
    pub(super) fn gizmo_gpu_font(
        context: *mut c_void,
        family: *const c_char,
        points: f32,
        dpi_x: u32,
        dpi_y: u32,
        metrics: *mut GpuMetrics,
    ) -> u32;
    pub(super) fn gizmo_gpu_appearance(
        context: *mut c_void,
        appearance: *const NativeAppearance,
    ) -> u32;
    pub(super) fn gizmo_gpu_preedit(context: *mut c_void, text: *const u8, len: usize) -> u32;
    pub(super) fn gizmo_gpu_ime_rect(
        context: *mut c_void,
        state: crate::ffi::RenderState,
        out: *mut GpuImeRect,
        visible: *mut bool,
    ) -> u32;
    pub(super) fn gizmo_gpu_search(
        context: *mut c_void,
        terminal: crate::ffi::Terminal,
        search: crate::ffi::Search,
    ) -> u32;
    pub(super) fn gizmo_gpu_copy_search(context: *mut c_void, destination: *mut c_void) -> u32;
    pub(super) fn gizmo_gpu_detach(context: *mut c_void) -> u32;
    pub(super) fn gizmo_gpu_error() -> *const c_char;
    pub(super) fn gizmo_gpu_info(context: *mut c_void) -> *const c_char;
    pub(super) fn gizmo_gpu_render(
        context: *mut c_void,
        terminal: crate::ffi::Terminal,
        snapshot: crate::ffi::RenderState,
        blink: bool,
        frame: *mut GpuFrameInfo,
    ) -> u32;
    pub(super) fn gizmo_gpu_stats(context: *mut c_void, out: *mut GpuStats);
    pub(super) fn gizmo_gpu_lease_latest(context: *mut c_void, frame: *mut GpuFrameInfo) -> u32;
    pub(super) fn gizmo_gpu_readback(context: *mut c_void, out: *mut NativePixels) -> u32;
    pub(super) fn gizmo_gpu_dmabuf_pool_new(
        context: *mut c_void,
        node: *const c_char,
        slots: u32,
        budget: u64,
        out: *mut *mut c_void,
    ) -> u32;
    pub(super) fn gizmo_gpu_dmabuf_pool_copy(
        pool: *mut c_void,
        context: *mut c_void,
        index: u32,
        idle: *const u8,
        out: *mut NativeDmabuf,
        completion: *mut *mut c_void,
    ) -> u32;
    pub(super) fn gizmo_gpu_dmabuf_pool_stats(pool: *mut c_void, out: *mut NativeExportStats);
    pub(super) fn gizmo_gpu_dmabuf_pool_free(pool: *mut c_void) -> u32;
    pub(super) fn gizmo_dmabuf_poll(fd: i32) -> i32;
    pub(super) fn gizmo_gpu_release(context: *mut c_void, completion: *mut c_void) -> u32;
    pub(super) fn gizmo_gpu_poison(context: *mut c_void);
    pub(super) fn gizmo_gpu_device_state(context: *mut c_void, out: *mut GpuDeviceState);
    pub(super) fn gizmo_gpu_device_lost(context: *mut c_void);
    pub(super) fn gizmo_gpu_host_device_state(host: *mut c_void, out: *mut GpuDeviceState);
    pub(super) fn gizmo_gpu_host_device_lost(host: *mut c_void);
    pub(super) fn gizmo_gpu_limits(context: *mut c_void, out: *mut GpuRenderLimits);
    pub(super) fn gizmo_gpu_hold_state(terminal: crate::ffi::Terminal, out: *mut NativeHold)
    -> u32;
    pub(super) fn gizmo_terminal_mouse_motion_tracking(
        terminal: crate::ffi::Terminal,
        out: *mut bool,
    ) -> u32;
    pub(super) fn gizmo_gpu_free(context: *mut c_void) -> u32;
    pub(super) fn gizmo_gpu_host_new(context: *mut c_void, out: *mut *mut c_void) -> u32;
    pub(super) fn gizmo_gpu_host_present(
        host: *mut c_void,
        context: *mut c_void,
        completion: *mut *mut c_void,
    ) -> u32;
    pub(super) fn gizmo_gpu_present_egl(
        context: *mut c_void,
        host: *const GpuEglContext,
        width: u32,
        height: u32,
        completion: *mut *mut c_void,
    ) -> u32;
    pub(super) fn gizmo_gpu_host_readback(host: *mut c_void, out: *mut NativePixels) -> u32;
    pub(super) fn gizmo_gpu_host_free(host: *mut c_void) -> u32;
}
pub(super) fn native_error(operation: &str) -> super::GpuError {
    // SAFETY: Both values describe the latest native failure on this thread.
    let (kind, name) = unsafe {
        (
            gizmo_gpu_error_kind(),
            CStr::from_ptr(gizmo_gpu_error())
                .to_string_lossy()
                .into_owned(),
        )
    };
    super::GpuError::native(operation, kind, name)
}
