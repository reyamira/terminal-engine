//! Independent EGL consumer. DMA-BUF storage stays leased until glFinish completes.
use super::Result;
use std::{
    ffi::{CStr, c_char, c_int, c_void},
    os::fd::AsRawFd,
    ptr,
};
use terminal_engine::{EglDevice, GpuDmabufLease, GpuEglContext};

#[link(name = "EGL")]
unsafe extern "C" {
    fn eglGetProcAddress(name: *const c_char) -> *const c_void;
    fn eglMakeCurrent(
        display: *mut c_void,
        draw: *mut c_void,
        read: *mut c_void,
        context: *mut c_void,
    ) -> u32;
    fn eglGetCurrentDisplay() -> *mut c_void;
    fn eglGetCurrentContext() -> *mut c_void;
    fn eglGetCurrentSurface(which: c_int) -> *mut c_void;
    fn eglGetError() -> c_int;
    fn eglQueryString(display: *mut c_void, name: c_int) -> *const c_char;
}

struct Current {
    display: *mut c_void,
    context: *mut c_void,
    draw: *mut c_void,
    read: *mut c_void,
    active: *mut c_void,
}
impl Current {
    fn bind(host: GpuEglContext) -> Result<Self> {
        // All contexts are owner-thread objects. Restore the previous EGL binding on return.
        let saved = unsafe {
            Self {
                display: eglGetCurrentDisplay(),
                context: eglGetCurrentContext(),
                draw: eglGetCurrentSurface(0x3059),
                read: eglGetCurrentSurface(0x305a),
                active: host.display,
            }
        };
        if unsafe { eglMakeCurrent(host.display, host.surface, host.surface, host.context) } == 0 {
            return Err(format!("consumer eglMakeCurrent: {:#x}", unsafe { eglGetError() }).into());
        }
        Ok(saved)
    }
}
impl Drop for Current {
    fn drop(&mut self) {
        let display = if self.display.is_null() {
            self.active
        } else {
            self.display
        };
        if unsafe { eglMakeCurrent(display, self.draw, self.read, self.context) } == 0 {
            eprintln!("consumer EGL binding restore failed: {:#x}", unsafe {
                eglGetError()
            });
        }
    }
}

// EGL's extension loader also exposes desktop GL functions. Every signature below
// comes from the corresponding Khronos API declaration, not a guessed cast.
unsafe fn function<T: Copy>(name: &CStr) -> Result<T> {
    let address = unsafe { eglGetProcAddress(name.as_ptr()) };
    if address.is_null() {
        return Err(format!("missing {}", name.to_string_lossy()).into());
    }
    Ok(unsafe { std::mem::transmute_copy(&address) })
}
macro_rules! functions {
    ($($field:ident: $ty:ty = $name:literal),* $(,)?) => {
        struct Gl { $($field: $ty,)* }
        impl Gl {
            fn load() -> Result<Self> {
                Ok(Self { $($field: unsafe { function($name)? },)* })
            }
        }
    }
}
functions! {
    create_image: unsafe extern "C" fn(*mut c_void, *mut c_void, u32, *mut c_void, *const c_int) -> *mut c_void = c"eglCreateImageKHR",
    destroy_image: unsafe extern "C" fn(*mut c_void, *mut c_void) -> u32 = c"eglDestroyImageKHR",
    image_target: unsafe extern "C" fn(u32, *mut c_void) = c"glEGLImageTargetTexture2DOES",
    gen_textures: unsafe extern "C" fn(c_int, *mut u32) = c"glGenTextures",
    delete_textures: unsafe extern "C" fn(c_int, *const u32) = c"glDeleteTextures",
    bind_texture: unsafe extern "C" fn(u32, u32) = c"glBindTexture",
    tex_storage: unsafe extern "C" fn(u32, c_int, u32, c_int, c_int) = c"glTexStorage2D",
    gen_framebuffers: unsafe extern "C" fn(c_int, *mut u32) = c"glGenFramebuffers",
    delete_framebuffers: unsafe extern "C" fn(c_int, *const u32) = c"glDeleteFramebuffers",
    bind_framebuffer: unsafe extern "C" fn(u32, u32) = c"glBindFramebuffer",
    attach_texture: unsafe extern "C" fn(u32, u32, u32, u32, c_int) = c"glFramebufferTexture2D",
    check_framebuffer: unsafe extern "C" fn(u32) -> u32 = c"glCheckFramebufferStatus",
    blit: unsafe extern "C" fn(c_int, c_int, c_int, c_int, c_int, c_int, c_int, c_int, u32, u32) = c"glBlitFramebuffer",
    disable: unsafe extern "C" fn(u32) = c"glDisable",
    flush: unsafe extern "C" fn() = c"glFlush",
    finish: unsafe extern "C" fn() = c"glFinish",
    read_pixels: unsafe extern "C" fn(c_int, c_int, c_int, c_int, u32, u32, *mut c_void) = c"glReadPixels",
    get_error: unsafe extern "C" fn() -> u32 = c"glGetError",
}
impl Gl {
    fn check(&self, operation: &str) -> Result<()> {
        let error = unsafe { (self.get_error)() };
        if error != 0 {
            return Err(format!("{operation}: GL {error:#x}").into());
        }
        Ok(())
    }
    unsafe fn framebuffer(&self, texture: u32, framebuffer: &mut u32) -> Result<()> {
        unsafe {
            (self.gen_framebuffers)(1, framebuffer);
            (self.bind_framebuffer)(0x8d40, *framebuffer);
            (self.attach_texture)(0x8d40, 0x8ce0, 0x0de1, texture, 0);
            let status = (self.check_framebuffer)(0x8d40);
            if status != 0x8cd5 {
                return Err(format!("consumer framebuffer incomplete: {status:#x}").into());
            }
        }
        self.check("attach consumer framebuffer")
    }
}

pub(super) struct Consumer {
    device: EglDevice,
    gl: Gl,
    image: *mut c_void,
    source: u32,
    source_fb: u32,
    target: u32,
    target_fb: u32,
    width: c_int,
    height: c_int,
}
impl Consumer {
    pub(super) fn new(node: &str) -> Result<Self> {
        let device = EglDevice::new(node)?;
        let _current = Current::bind(device.handles())?;
        let extensions = unsafe { eglQueryString(device.handles().display, 0x3055) };
        if extensions.is_null()
            || !unsafe { CStr::from_ptr(extensions) }
                .to_bytes()
                .split(|b| *b == b' ')
                .any(|s| s == b"EGL_EXT_image_dma_buf_import")
        {
            return Err("consumer lacks EGL_EXT_image_dma_buf_import".into());
        }
        Ok(Self {
            device,
            gl: Gl::load()?,
            image: ptr::null_mut(),
            source: 0,
            source_fb: 0,
            target: 0,
            target_fb: 0,
            width: 0,
            height: 0,
        })
    }
    pub(super) fn import(&mut self, frame: &GpuDmabufLease) -> Result<()> {
        if !self.image.is_null() {
            return Err("consumer supports one cached storage allocation".into());
        }
        if frame.fourcc != u32::from_le_bytes(*b"AR24") || frame.modifier != 0 {
            return Err("consumer expects single-plane linear ARGB8888".into());
        }
        self.width = frame.width.try_into()?;
        self.height = frame.height.try_into()?;
        let offset = c_int::try_from(frame.offset)?;
        let stride = c_int::try_from(frame.stride)?;
        let _current = Current::bind(self.device.handles())?;
        let attributes = [
            0x3057,
            self.width,
            0x3056,
            self.height,
            0x3271,
            frame.fourcc as c_int,
            0x3272,
            frame.fd().as_raw_fd(),
            0x3273,
            offset,
            0x3274,
            stride,
            0x3038,
        ];
        unsafe {
            self.image = (self.gl.create_image)(
                self.device.handles().display,
                ptr::null_mut(),
                0x3270,
                ptr::null_mut(),
                attributes.as_ptr(),
            );
            if self.image.is_null() {
                return Err(format!("DMA-BUF EGLImage import: {:#x}", eglGetError()).into());
            }
            (self.gl.gen_textures)(1, &mut self.source);
            (self.gl.bind_texture)(0x0de1, self.source);
            (self.gl.image_target)(0x0de1, self.image);
            self.gl.framebuffer(self.source, &mut self.source_fb)?;
            (self.gl.gen_textures)(1, &mut self.target);
            (self.gl.bind_texture)(0x0de1, self.target);
            (self.gl.tex_storage)(0x0de1, 1, 0x8058, self.width, self.height); // GL_RGBA8
            self.gl.framebuffer(self.target, &mut self.target_fb)?;
        }
        self.gl.check("import DMA-BUF")
    }
    pub(super) fn present(&mut self) -> Result<()> {
        let _current = Current::bind(self.device.handles())?;
        unsafe {
            (self.gl.disable)(0x8db9); // GL_FRAMEBUFFER_SRGB: preserve encoded bytes.
            (self.gl.bind_framebuffer)(0x8ca8, self.source_fb);
            (self.gl.bind_framebuffer)(0x8ca9, self.target_fb);
            (self.gl.blit)(
                0,
                0,
                self.width,
                self.height,
                0,
                0,
                self.width,
                self.height,
                0x4000,
                0x2600,
            );
            (self.gl.flush)();
        }
        self.gl.check("imported consumer GPU blit")
    }
    pub(super) fn finish(&mut self) -> Result<()> {
        let _current = Current::bind(self.device.handles())?;
        unsafe {
            (self.gl.finish)();
        }
        self.gl.check("consumer glFinish")
    }
    pub(super) fn readback(&mut self) -> Result<Vec<u8>> {
        let _current = Current::bind(self.device.handles())?;
        let mut data = vec![0; self.width as usize * self.height as usize * 4];
        unsafe {
            (self.gl.bind_framebuffer)(0x8ca8, self.target_fb);
            (self.gl.read_pixels)(
                0,
                0,
                self.width,
                self.height,
                0x1908,
                0x1401,
                data.as_mut_ptr().cast(),
            );
        }
        self.gl.check("consumer diagnostic readback")?;
        Ok(data)
    }
    pub(super) fn close(&mut self) -> Result<()> {
        if self.device.handles().display.is_null() {
            return Ok(());
        }
        {
            let _current = Current::bind(self.device.handles())?;
            unsafe {
                (self.gl.delete_framebuffers)(2, [self.source_fb, self.target_fb].as_ptr());
                (self.gl.delete_textures)(2, [self.source, self.target].as_ptr());
                self.source_fb = 0;
                self.target_fb = 0;
                self.source = 0;
                self.target = 0;
                if !self.image.is_null() {
                    if (self.gl.destroy_image)(self.device.handles().display, self.image) == 0 {
                        return Err(
                            format!("consumer EGLImage destruction: {:#x}", eglGetError()).into(),
                        );
                    }
                    self.image = ptr::null_mut();
                }
            }
            self.gl.check("consumer cleanup")?;
        }
        self.device.close()?;
        Ok(())
    }
}
impl Drop for Consumer {
    fn drop(&mut self) {
        if let Err(error) = self.close() {
            eprintln!("{error}");
        }
    }
}
