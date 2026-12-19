//! Private extension to the bundled VT library. The owner writes up to one
//! APC boundary; replicas consume that same slice before the next write.
use super::{Boundary, Result, Terminal, WriteStop, ffi};
use std::{
    collections::HashSet,
    ffi::c_void,
    ptr,
    time::{Duration, Instant},
};

#[repr(C)]
struct Exchange {
    pixels: *mut c_void,
    timer: Option<extern "C" fn(*mut c_void, usize)>,
    context: *mut c_void,
    replay: bool,
    share: bool,
    external_only: bool,
    external: bool,
}

/// Validated decoded pixels, borrowed only for one native exchange.
#[derive(Clone, Copy, Debug)]
pub struct DecodedImage<'a> {
    pub id: u32,
    pub number: u32,
    pub width: u32,
    pub height: u32,
    pub channels: u8,
    pub transient: bool,
    pub pixels: &'a [u8],
}

#[repr(C)]
struct ImageData {
    id: u32,
    number: u32,
    width: u32,
    height: u32,
    channels: u32,
    transient: bool,
    pixels: *const u8,
    len: usize,
}

unsafe extern "C" {
    fn terminal_engine_set_exchange(term: ffi::Terminal, slot: *mut Exchange);
    fn terminal_engine_release_image(pixels: *mut c_void);
    fn terminal_engine_share_snapshot(source: ffi::Terminal, dest: ffi::Terminal);
    fn terminal_engine_image_data(pixels: *mut c_void, data: *mut ImageData);
    fn terminal_engine_import_image(data: *const ImageData) -> *mut c_void;
    fn terminal_engine_duplicate_pixels(
        term: ffi::Terminal,
        ctx: *mut c_void,
        first: extern "C" fn(*mut c_void, *mut c_void) -> bool,
    ) -> u64;
}

/// Reuse matching decoded roots, without transferring screen state or grants.
pub fn share_snapshot(source: &Terminal<'_, '_>, dest: &mut Terminal<'_, '_>) {
    // SAFETY: distinct live handles. Source bytes remain at their original
    // address; the destination is exclusive during the replacement.
    unsafe { terminal_engine_share_snapshot(source.inner.as_raw(), dest.inner.as_raw()) }
}

/// Count shared roots already charged to another live terminal in this sample.
pub fn duplicate_bytes(term: &Terminal<'_, '_>, seen: &mut HashSet<usize>) -> u64 {
    extern "C" fn first(ctx: *mut c_void, pixels: *mut c_void) -> bool {
        // SAFETY: synchronous, non-reentrant visitor; addresses are opaque IDs.
        unsafe { &mut *ctx.cast::<HashSet<usize>>() }.insert(pixels.addr())
    }
    // SAFETY: the set and terminal outlive all callbacks.
    unsafe {
        terminal_engine_duplicate_pixels(term.inner.as_raw(), ptr::from_mut(seen).cast(), first)
    }
}

#[derive(Default)]
struct Timer {
    started: Option<Instant>,
    decoded: Option<(usize, Duration)>,
}

extern "C" fn measure(context: *mut c_void, bytes: usize) {
    // SAFETY: only called synchronously inside `capture`, with its local timer.
    let timer = unsafe { &mut *context.cast::<Timer>() };
    if bytes == 0 {
        timer.started = Some(Instant::now());
    } else if let Some(start) = timer.started.take() {
        timer.decoded = Some((bytes, start.elapsed()));
    }
}

struct Reset(ffi::Terminal);
impl Drop for Reset {
    fn drop(&mut self) {
        // SAFETY: the private guard cannot outlive the exclusive terminal borrow.
        unsafe { terminal_engine_set_exchange(self.0, ptr::null_mut()) };
    }
}

impl Exchange {
    fn attach(&mut self, terminal: &mut Terminal<'_, '_>) -> Reset {
        let raw = terminal.inner.as_raw();
        // SAFETY: both callers keep this slot stationary until Reset clears it.
        unsafe { terminal_engine_set_exchange(raw, self) };
        Reset(raw)
    }
}

impl Drop for Exchange {
    fn drop(&mut self) {
        if !self.pixels.is_null() {
            // SAFETY: one native reference belongs to this non-cloneable slot.
            unsafe { terminal_engine_release_image(self.pixels) };
        }
    }
}

pub struct ImageTurn<'a> {
    exchange: Exchange,
    pub decoded: Option<(usize, Duration)>,
    pub stop: Option<WriteStop>,
    bytes: &'a [u8],
}

impl std::fmt::Debug for ImageTurn<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImageTurn")
            .field("consumed", &self.bytes.len())
            .field("decoded", &self.decoded)
            .finish_non_exhaustive()
    }
}

impl<'a> ImageTurn<'a> {
    pub fn capture(
        terminal: &mut Terminal<'_, '_>,
        bytes: &'a [u8],
        boundaries: Boundary,
        share: bool,
        timing: bool,
    ) -> Result<Self> {
        let mut timer = Timer::default();
        let mut exchange = Exchange {
            pixels: ptr::null_mut(),
            timer: timing.then_some(measure),
            context: ptr::from_mut(&mut timer).cast(),
            replay: false,
            share,
            external_only: false,
            external: false,
        };
        let stop = {
            let _reset = exchange.attach(terminal);
            terminal.vt_write_until(bytes, boundaries | Boundary::APC_END)?
        };
        exchange.context = ptr::null_mut();
        exchange.timer = None;
        exchange.replay = true;
        let consumed = stop.as_ref().map_or(bytes.len(), |stop| stop.consumed);
        Ok(Self {
            exchange,
            decoded: timer.decoded,
            stop,
            bytes: &bytes[..consumed],
        })
    }

    /// Replay external acquisitions without opening any host resource.
    /// Direct image commands still use their original inline payload.
    pub fn replay(
        terminal: &mut Terminal<'_, '_>,
        bytes: &'a [u8],
        boundaries: Boundary,
        image: Option<DecodedImage<'_>>,
    ) -> Result<Self> {
        let mut exchange = Exchange {
            pixels: ptr::null_mut(),
            timer: None,
            context: ptr::null_mut(),
            replay: true,
            share: true,
            external_only: true,
            external: false,
        };
        if let Some(image) = image {
            let data = ImageData {
                id: image.id,
                number: image.number,
                width: image.width,
                height: image.height,
                channels: image.channels.into(),
                transient: image.transient,
                pixels: image.pixels.as_ptr(),
                len: image.pixels.len(),
            };
            // SAFETY: native code validates the dimensions and copies the slice.
            exchange.pixels = unsafe { terminal_engine_import_image(&data) };
            if exchange.pixels.is_null() {
                return Err(super::Error::InvalidValue);
            }
        }
        let stop = {
            let _reset = exchange.attach(terminal);
            terminal.vt_write_until(bytes, boundaries | Boundary::APC_END)?
        };
        exchange.external_only = false;
        let consumed = stop.as_ref().map_or(bytes.len(), |stop| stop.consumed);
        Ok(Self {
            exchange,
            decoded: None,
            stop,
            bytes: &bytes[..consumed],
        })
    }

    pub fn acquired(&self) -> Option<DecodedImage<'_>> {
        if !self.exchange.external || self.exchange.pixels.is_null() {
            return None;
        }
        let mut data = ImageData {
            id: 0,
            number: 0,
            width: 0,
            height: 0,
            channels: 0,
            transient: false,
            pixels: ptr::null(),
            len: 0,
        };
        // SAFETY: the exchange owns this root, which outlives the returned borrow.
        unsafe { terminal_engine_image_data(self.exchange.pixels, &mut data) };
        Some(DecodedImage {
            id: data.id,
            number: data.number,
            width: data.width,
            height: data.height,
            channels: data.channels as u8,
            transient: data.transient,
            // SAFETY: native image_data exposes exactly the owned decoded root.
            pixels: unsafe { std::slice::from_raw_parts(data.pixels, data.len) },
        })
    }

    pub fn mirror(&mut self, terminal: &mut Terminal<'_, '_>) {
        let _reset = self.exchange.attach(terminal);
        terminal.vt_write(self.bytes);
    }
}
