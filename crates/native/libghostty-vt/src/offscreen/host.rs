//! EGL host contracts, shared device state, and owned GPU consumers.

use super::ffi::{
    NativePixels, gizmo_gpu_host_device_lost, gizmo_gpu_host_device_state, gizmo_gpu_host_free,
    gizmo_gpu_host_new, gizmo_gpu_host_present, gizmo_gpu_host_readback, native_error,
};
use super::{GpuFrame, GpuPixels, GpuRenderer, Result, frame::pixels};
use std::{ffi::c_void, marker::PhantomData, ptr::NonNull, rc::Rc};

/// Explicit Linux EGL/OpenGL 4.3 host contract, not portable GPU handles.
///
/// The host owns these objects. They must remain live on this thread until
/// all associated renderers, hosts, and leases close. `surface` may be null
/// for a surfaceless context. No GLX, GLES, Vulkan, or unrelated share group.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct GpuEglContext {
    /// Caller-owned initialized EGLDisplay.
    pub display: *mut c_void,
    /// Caller-owned desktop OpenGL context.
    pub context: *mut c_void,
    /// EGL draw/read surface, or null for surfaceless.
    pub surface: *mut c_void,
}
/// Shared device generation. Loss affects every renderer and consumer in it.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GpuDeviceState {
    /// Stable group key. Owned devices use group 1.
    pub group: u64,
    /// Unique generation; old textures and fences cannot cross generations.
    pub generation: u64,
    /// 0: live, 1: explicit host notification, 2: observed EGL/GL loss.
    pub loss: u32,
    /// Whether a caller owns the original EGL display and sharing context.
    pub external: u32,
}
impl GpuDeviceState {
    /// Whether this generation rejects new GPU work.
    pub fn is_lost(self) -> bool {
        self.loss != 0
    }
}

/// Owned shared EGL consumer. It samples via a GPU framebuffer blit.
/// It does not own a Session or terminal, and does not read pixels when presenting.
#[derive(Debug)]
pub struct GpuHost {
    context: Option<NonNull<c_void>>,
    presentations: u64,
    readbacks: u64,
    thread_bound: PhantomData<Rc<()>>,
}
impl GpuHost {
    fn raw(&self) -> Result<*mut c_void> {
        self.context
            .map(NonNull::as_ptr)
            .ok_or("GPU host is closed".into())
    }
    /// Current retained device generation.
    pub fn device_state(&self) -> Result<GpuDeviceState> {
        let mut out = GpuDeviceState::default();
        // SAFETY: The host independently retains this native generation.
        unsafe { gizmo_gpu_host_device_state(self.raw()?, &mut out) };
        Ok(out)
    }
    /// Report host-observed group loss without causing a driver fault.
    pub fn notify_device_loss(&self) -> Result<()> {
        // SAFETY: This only marks the retained generation.
        unsafe { gizmo_gpu_host_device_lost(self.raw()?) };
        Ok(())
    }
    /// Rebind to a recovered renderer; old resources retain their generation
    /// until checked cleanup succeeds.
    pub fn recover(&mut self, renderer: &GpuRenderer) -> Result<()> {
        let replacement = renderer.create_host()?;
        self.close()?;
        *self = replacement;
        Ok(())
    }
    /// Copy the leased texture into this host's GPU target with GL fences.
    pub fn present(&mut self, frame: &mut GpuFrame<'_>) -> Result<()> {
        if frame.consumed {
            return Err("frame already has a consumer".into());
        }
        // SAFETY: Native checks device/share-group identity before using texture/fence.
        if unsafe {
            gizmo_gpu_host_present(self.raw()?, frame.renderer.raw()?, &mut frame.completion)
        } != 0
        {
            frame.renderer.poisoned = true;
            return Err(native_error("shared EGL texture consumption failed"));
        }
        frame.consumed = true;
        self.presentations += 1;
        Ok(())
    }
    /// Successful native consumer submissions.
    pub fn presentations(&self) -> u64 {
        self.presentations
    }
    /// Explicit diagnostic reads of the consumer target.
    pub fn diagnostic_readbacks(&self) -> u64 {
        self.readbacks
    }
    /// Optional proof output from the consumer target, not the producer.
    pub fn readback(&mut self) -> Result<GpuPixels<'_>> {
        let mut out = NativePixels::default();
        // SAFETY: Pixel storage belongs to the exclusively borrowed host.
        if unsafe { gizmo_gpu_host_readback(self.raw()?, &mut out) } != 0 {
            return Err(native_error("consumer diagnostic readback failed"));
        }
        self.readbacks += 1;
        // SAFETY: Returned storage remains owned by this exclusive host borrow.
        unsafe { pixels(out) }
    }
    /// Release the consumer target, context, and shared device reference.
    pub fn close(&mut self) -> Result<()> {
        if let Some(context) = self.context {
            // SAFETY: No borrowed pixels survive exclusive close.
            if unsafe { gizmo_gpu_host_free(context.as_ptr()) } != 0 {
                return Err(native_error(
                    "cannot close EGL consumer; resources remain owned",
                ));
            }
            self.context = None;
        }
        Ok(())
    }
}
impl Drop for GpuHost {
    fn drop(&mut self) {
        if let Err(error) = self.close() {
            eprintln!("{error}");
        }
    }
}

impl GpuRenderer {
    /// Create an independent surfaceless context in this renderer's share group.
    pub fn create_host(&self) -> Result<GpuHost> {
        let mut out = std::ptr::null_mut();
        // SAFETY: The native host retains its shared device independently.
        if unsafe { gizmo_gpu_host_new(self.raw()?, &mut out) } != 0 {
            return Err(native_error("cannot create shared EGL consumer context"));
        }
        Ok(GpuHost {
            context: NonNull::new(out),
            presentations: 0,
            readbacks: 0,
            thread_bound: PhantomData,
        })
    }
}
