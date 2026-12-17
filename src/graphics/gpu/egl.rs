//! Owner-thread surfaceless EGL host on one exact DRM render node.

use crate::GpuEglContext;
use std::{
    collections::BTreeMap,
    ffi::{CStr, c_char, c_int, c_void},
    marker::PhantomData,
    ptr,
    rc::Rc,
    sync::Mutex,
};

use crate::{Error, ErrorKind, Result};

#[link(name = "EGL")]
unsafe extern "C" {
    fn eglGetProcAddress(name: *const c_char) -> *const c_void;
    fn eglInitialize(display: *mut c_void, major: *mut c_int, minor: *mut c_int) -> u32;
    fn eglBindAPI(api: u32) -> u32;
    fn eglChooseConfig(
        display: *mut c_void,
        attributes: *const c_int,
        configs: *mut *mut c_void,
        size: c_int,
        count: *mut c_int,
    ) -> u32;
    fn eglCreateContext(
        display: *mut c_void,
        config: *mut c_void,
        share: *mut c_void,
        attributes: *const c_int,
    ) -> *mut c_void;
    fn eglDestroyContext(display: *mut c_void, context: *mut c_void) -> u32;
    fn eglTerminate(display: *mut c_void) -> u32;
    fn eglGetError() -> c_int;
}

// EGL initialization belongs to the display, not to each eglInitialize call.
// Keep acquisition and last-release termination in one process-wide critical
// section. A Weak/Arc registry would allow reacquisition during final teardown.
static DISPLAYS: Mutex<BTreeMap<usize, usize>> = Mutex::new(BTreeMap::new());

// A lease has no independent Drop: if context destruction or display termination
// fails, retain its registry reference rather than claim native ownership ended.

struct DisplayLease {
    raw: *mut c_void,
}

impl DisplayLease {
    fn acquire(raw: *mut c_void) -> Result<Self> {
        let mut displays = DISPLAYS
            .lock()
            .map_err(|_| "EGL display ownership lock poisoned")?;
        if let Some(references) = displays.get_mut(&(raw as usize)) {
            *references += 1;
        } else {
            if unsafe { eglInitialize(raw, ptr::null_mut(), ptr::null_mut()) } == 0 {
                return Err(error("cannot initialize selected EGL display").into());
            }
            displays.insert(raw as usize, 1);
        }
        Ok(Self { raw })
    }

    fn release(&mut self) -> Result<()> {
        let mut displays = DISPLAYS
            .lock()
            .map_err(|_| "EGL display ownership lock poisoned")?;
        let references = displays
            .get_mut(&(self.raw as usize))
            .expect("registered EGL display lease");
        if *references == 1 {
            if unsafe { eglTerminate(self.raw) } == 0 {
                return Err(error("producer host display teardown failed").into());
            }
            displays.remove(&(self.raw as usize));
        } else {
            *references -= 1;
        }
        self.raw = ptr::null_mut();
        Ok(())
    }
}

/// An initialized desktop OpenGL 4.3 sharing context, bound to its owner thread.
/// Close every renderer and export pool that borrows its handles before closing it.
/// Devices share display initialization, but never their owner-thread contexts.
/// Borrowers must not terminate the display and must obey the external EGL host contract.
pub struct Device {
    handles: GpuEglContext,
    display: DisplayLease,
    thread_bound: PhantomData<Rc<()>>,
}

impl Device {
    pub fn new(node: &str) -> Result<Self> {
        type Query = unsafe extern "C" fn(c_int, *mut *mut c_void, *mut c_int) -> u32;
        type Name = unsafe extern "C" fn(*mut c_void, c_int) -> *const c_char;
        type Display = unsafe extern "C" fn(u32, *mut c_void, *const c_int) -> *mut c_void;

        unsafe fn function<T: Copy>(name: &CStr) -> Result<T> {
            let pointer = unsafe { eglGetProcAddress(name.as_ptr()) };
            if pointer.is_null() {
                return Err(Error::new(
                    ErrorKind::Unsupported,
                    format!("missing {}", name.to_string_lossy()),
                ));
            }
            // SAFETY: Each private call supplies the exact named EGL extension signature.
            Ok(unsafe { std::mem::transmute_copy(&pointer) })
        }

        // SAFETY: Published EGL extension signatures, used only on this owner thread.
        let query: Query = unsafe { function(c"eglQueryDevicesEXT")? };
        let name: Name = unsafe { function(c"eglQueryDeviceStringEXT")? };
        let display: Display = unsafe { function(c"eglGetPlatformDisplayEXT")? };
        let requested = std::fs::canonicalize(node)?;
        let mut count = 0;
        if unsafe { query(0, ptr::null_mut(), &mut count) } == 0 {
            return Err(error("cannot enumerate EGL devices").into());
        }
        let mut devices = vec![ptr::null_mut(); count as usize];
        if unsafe { query(count, devices.as_mut_ptr(), &mut count) } == 0 {
            return Err(error("cannot read EGL devices").into());
        }
        for device in devices.into_iter().take(count as usize) {
            let path = unsafe { name(device, 0x3377) }; // EGL_DRM_RENDER_NODE_FILE_EXT
            if path.is_null() {
                continue;
            }
            let path = unsafe { CStr::from_ptr(path) }.to_string_lossy();
            if std::fs::canonicalize(path.as_ref()).ok().as_ref() != Some(&requested) {
                continue;
            }
            let raw = unsafe { display(0x313f, device, ptr::null()) }; // EGL_PLATFORM_DEVICE_EXT
            if raw.is_null() {
                return Err(error("cannot open selected EGL device").into());
            }
            let lease = DisplayLease::acquire(raw)?;
            let mut owner = Self {
                handles: GpuEglContext {
                    display: raw,
                    context: ptr::null_mut(),
                    surface: ptr::null_mut(),
                },
                display: lease,
                thread_bound: PhantomData,
            };
            if unsafe { eglBindAPI(0x30a2) } == 0 {
                return Err(error("cannot bind desktop OpenGL").into());
            }
            // EGL sorts smaller buffers first without channel minima. An RGB565
            // context cannot present into the renderer's RGBA8 pbuffers.
            let attributes = [
                0x3040, 0x0008, // EGL_RENDERABLE_TYPE, EGL_OPENGL_BIT
                0x3033, 0x0001, // EGL_SURFACE_TYPE, EGL_PBUFFER_BIT
                0x3024, 8, // EGL_RED_SIZE
                0x3023, 8, // EGL_GREEN_SIZE
                0x3022, 8, // EGL_BLUE_SIZE
                0x3021, 8,      // EGL_ALPHA_SIZE
                0x3038, // EGL_NONE
            ];
            let mut config = ptr::null_mut();
            if unsafe { eglChooseConfig(raw, attributes.as_ptr(), &mut config, 1, &mut count) } == 0
                || count != 1
            {
                return Err(error("selected device has no RGBA8 OpenGL pbuffer config").into());
            }
            let context_attributes = [0x3098, 4, 0x30fb, 3, 0x30fd, 1, 0x3038];
            owner.handles.context = unsafe {
                eglCreateContext(raw, config, ptr::null_mut(), context_attributes.as_ptr())
            };
            if owner.handles.context.is_null() {
                return Err(error("cannot create selected device sharing context").into());
            }
            return Ok(owner);
        }
        Err(Error::new(
            ErrorKind::Unsupported,
            format!("no EGL device matches {node}"),
        ))
    }

    /// Borrowed handles, valid until this host closes on its owner thread.
    pub fn handles(&self) -> GpuEglContext {
        self.handles
    }

    pub fn close(&mut self) -> Result<()> {
        if self.handles.display.is_null() {
            return Ok(());
        }
        if !self.handles.context.is_null() {
            if unsafe { eglDestroyContext(self.handles.display, self.handles.context) } == 0 {
                return Err(error("producer host context teardown failed").into());
            }
            self.handles.context = ptr::null_mut();
        }
        self.display.release()?;
        self.handles.display = ptr::null_mut();
        Ok(())
    }
}

#[derive(Debug)]
struct EglError {
    operation: String,
    code: c_int,
}
impl std::fmt::Display for EglError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: EGL {:#x}", self.operation, self.code)
    }
}
impl std::error::Error for EglError {}

fn error(message: &str) -> Error {
    let code = unsafe { eglGetError() };
    let kind = match code {
        0x300e => ErrorKind::DeviceLost,  // EGL_CONTEXT_LOST
        0x3003 => ErrorKind::OutOfMemory, // EGL_BAD_ALLOC
        0x3001 | 0x3005 | 0x3009 => ErrorKind::Unsupported,
        _ => ErrorKind::Native,
    };
    Error::with_source(
        kind,
        EglError {
            operation: message.into(),
            code,
        },
    )
}

impl Drop for Device {
    fn drop(&mut self) {
        if let Err(error) = self.close() {
            eprintln!("{error}");
        }
    }
}
