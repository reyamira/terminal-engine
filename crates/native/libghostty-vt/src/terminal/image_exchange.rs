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
}

unsafe extern "C" {
    fn terminal_engine_set_exchange(term: ffi::Terminal, slot: *mut Exchange);
    fn terminal_engine_release_image(pixels: *mut c_void);
    fn terminal_engine_share_snapshot(source: ffi::Terminal, dest: ffi::Terminal);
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

    pub fn mirror(&mut self, terminal: &mut Terminal<'_, '_>) {
        let _reset = self.exchange.attach(terminal);
        terminal.vt_write(self.bytes);
    }
}
