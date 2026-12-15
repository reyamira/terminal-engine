//! Real pbuffer presentation targets on one application-owned EGL context.
use super::Result;
use glow::HasContext;
use khronos_egl as egl;
use terminal_engine::GpuEglContext;

pub(super) struct Presenter {
    egl: egl::DynamicInstance<egl::EGL1_4>,
    display: egl::Display,
    context: egl::Context,
    config: egl::Config,
    surfaces: Vec<egl::Surface>,
    gl: glow::Context,
    dimensions: (u32, u32),
}

impl Presenter {
    // The caller keeps the device alive until this owner-thread presenter drops.
    pub(super) fn new(handles: GpuEglContext) -> Result<Self> {
        // SAFETY: The handles belong to the live owner-thread EglDevice.
        unsafe {
            let egl = egl::DynamicInstance::<egl::EGL1_4>::load_required()?;
            let display = egl::Display::from_ptr(handles.display);
            let context = egl::Context::from_ptr(handles.context);
            let id = egl.query_context(display, context, egl::CONFIG_ID)?;
            let config = egl
                .choose_first_config(display, &[egl::CONFIG_ID, id, egl::NONE])?
                .ok_or("missing presentation pbuffer config")?;
            egl.make_current(display, None, None, Some(context))?;
            let gl = glow::Context::from_loader_function(|name| {
                egl.get_proc_address(name)
                    .map_or(std::ptr::null(), |f| f as *const _)
            });
            Ok(Self {
                egl,
                display,
                context,
                config,
                surfaces: Vec::new(),
                gl,
                dimensions: (0, 0),
            })
        }
    }

    pub(super) fn handles(&self) -> GpuEglContext {
        GpuEglContext {
            display: self.display.as_ptr(),
            context: self.context.as_ptr(),
            surface: std::ptr::null_mut(),
        }
    }

    pub(super) fn create_targets(&mut self, dimensions: (u32, u32), views: usize) -> Result<()> {
        self.dimensions = dimensions;
        self.surfaces.reserve(views);
        let attributes = [
            egl::WIDTH,
            dimensions.0.try_into()?,
            egl::HEIGHT,
            dimensions.1.try_into()?,
            egl::NONE,
        ];
        for _ in 0..views {
            self.surfaces.push(self.egl.create_pbuffer_surface(
                self.display,
                self.config,
                &attributes,
            )?);
        }
        Ok(())
    }

    pub(super) fn target(&self, index: usize) -> GpuEglContext {
        GpuEglContext {
            surface: self.surfaces[index].as_ptr(),
            ..self.handles()
        }
    }

    pub(super) fn wait(&self) -> Result<()> {
        // Native present_egl restores this same context. Its producer WaitSync
        // commands precede every blit and this final fence.
        unsafe {
            let fence = self.gl.fence_sync(glow::SYNC_GPU_COMMANDS_COMPLETE, 0)?;
            let status =
                self.gl
                    .client_wait_sync(fence, glow::SYNC_FLUSH_COMMANDS_BIT, 2_000_000_000);
            self.gl.delete_sync(fence);
            if status != glow::ALREADY_SIGNALED && status != glow::CONDITION_SATISFIED {
                return Err(format!(
                    "GPU presentation did not complete within two seconds: {status:#x}"
                )
                .into());
            }
            self.check_gl()
        }
    }

    pub(super) fn readback(&self, index: usize, rgba: &mut Vec<u8>) -> Result<()> {
        // SAFETY: No producer lease is live; this pbuffer is exclusively owned.
        unsafe {
            let target = Some(self.surfaces[index]);
            self.egl
                .make_current(self.display, target, target, Some(self.context))?;
            self.gl.bind_framebuffer(glow::READ_FRAMEBUFFER, None);
            rgba.resize(
                self.dimensions.0 as usize * self.dimensions.1 as usize * 4,
                0,
            );
            self.gl.read_pixels(
                0,
                0,
                self.dimensions.0 as i32,
                self.dimensions.1 as i32,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(rgba)),
            );
            self.check_gl()?;
            self.egl
                .make_current(self.display, None, None, Some(self.context))?;
        }
        // EGL bytes have a bottom-left origin. Normalize in place, outside timing.
        let stride = self.dimensions.0 as usize * 4;
        for y in 0..self.dimensions.1 as usize / 2 {
            let (before, after) = rgba.split_at_mut((self.dimensions.1 as usize - 1 - y) * stride);
            before[y * stride..(y + 1) * stride].swap_with_slice(&mut after[..stride]);
        }
        Ok(())
    }

    unsafe fn check_gl(&self) -> Result<()> {
        let error = unsafe { self.gl.get_error() };
        if error != glow::NO_ERROR {
            return Err(format!("EGL presentation GL error: {error:#x}").into());
        }
        Ok(())
    }
}

impl Drop for Presenter {
    fn drop(&mut self) {
        let _ = self.egl.make_current(self.display, None, None, None);
        for surface in self.surfaces.drain(..) {
            let _ = self.egl.destroy_surface(self.display, surface);
        }
    }
}
