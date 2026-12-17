//! Exclusive texture leases, completion fences, and borrowed diagnostic pixels.

use super::ffi::{NativePixels, gizmo_gpu_present_egl, gizmo_gpu_release, native_error};
use super::{GpuEglContext, GpuError, GpuErrorKind, GpuRenderer, Result};
use std::ffi::c_void;

/// OpenGL texture metadata. Only the associated EGL share group can use it.
/// The texture is GL_TEXTURE_2D, GL_SRGB8_ALPHA8, bottom-left, premultiplied.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct GpuFrameInfo {
    /// OpenGL texture name, valid only during the lease.
    pub texture: u32,
    /// Texture width in pixels.
    pub width: u32,
    /// Texture height in pixels.
    pub height: u32,
    /// OpenGL internal format, GL_SRGB8_ALPHA8.
    pub format: u32,
    /// Renderer-local output generation.
    pub generation: u64,
    /// Shared EGL display/device identity.
    pub device: u64,
    /// Producer context/share-group attachment identity.
    pub context: u64,
}

/// One outstanding lease per renderer. It prevents render/resize/close/reuse.
/// Drop waits in the producer stream for the consumer fence before reuse.
#[derive(Debug)]
pub struct GpuFrame<'a> {
    pub(super) renderer: &'a mut GpuRenderer,
    pub(super) info: GpuFrameInfo,
    pub(super) completion: *mut c_void,
    pub(super) released: bool,
    pub(super) consumed: bool,
}
impl GpuFrame<'_> {
    /// Texture metadata for this live lease.
    pub fn info(&self) -> GpuFrameInfo {
        self.info
    }
    /// Check before directly submitting this texture to an external consumer.
    /// Native presentation and release also reject or retire stale generations.
    pub fn is_stale(&self) -> Result<bool> {
        Ok(self.renderer.device_state()?.is_lost())
    }
    /// Present to the explicit external host's default framebuffer.
    /// Swap the host window after this call. No CPU readback occurs.
    ///
    /// # Safety
    /// `host` must be the live EGL host used by `GpuRenderer::from_egl`.
    /// Its default framebuffer must be available for exclusive drawing.
    pub unsafe fn present_egl(
        &mut self,
        host: GpuEglContext,
        width: u32,
        height: u32,
    ) -> Result<()> {
        if self.consumed {
            return Err("frame already has a consumer".into());
        }
        // SAFETY: The caller guarantees external EGL lifetime and exclusivity.
        if unsafe {
            gizmo_gpu_present_egl(
                self.renderer.raw()?,
                &host,
                width,
                height,
                &mut self.completion,
            )
        } != 0
        {
            self.renderer.poisoned = true;
            return Err(native_error("external EGL presentation failed"));
        }
        self.consumed = true;
        Ok(())
    }
    /// Release the texture after its consumer completion fence.
    pub fn release(mut self) -> Result<()> {
        self.finish()
    }
    fn finish(&mut self) -> Result<()> {
        if self.released {
            return Ok(());
        }
        self.released = true;
        // SAFETY: This lease is the only owner of the consumer completion fence.
        if unsafe { gizmo_gpu_release(self.renderer.raw()?, self.completion) } != 0 {
            self.renderer.orphaned_completion = Some(self.completion);
            self.renderer.poisoned = true;
            return Err(native_error(
                "GPU lease release failed; recover or close before reuse",
            ));
        }
        Ok(())
    }
}
impl Drop for GpuFrame<'_> {
    fn drop(&mut self) {
        if let Err(error) = self.finish() {
            eprintln!("{error}");
        }
    }
}

/// Optional tightly packed bottom-left premultiplied RGBA8 sRGB readback.
#[derive(Debug)]
pub struct GpuPixels<'a> {
    /// Borrowed native pixel bytes.
    pub data: &'a [u8],
    /// Pixel width.
    pub width: u32,
    /// Pixel height.
    pub height: u32,
}
pub(super) unsafe fn pixels<'a>(out: NativePixels) -> Result<GpuPixels<'a>> {
    if out.data.is_null() || out.len != out.width as usize * out.height as usize * 4 {
        return Err(GpuError::new(
            GpuErrorKind::InvalidData,
            "invalid native pixel dimensions",
        ));
    }
    // SAFETY: Only callers owning an exclusive renderer/host borrow invoke this.
    Ok(GpuPixels {
        data: unsafe { std::slice::from_raw_parts(out.data, out.len) },
        width: out.width,
        height: out.height,
    })
}
