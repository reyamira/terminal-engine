//! One C entry point for the typed SDK operations in the installed schema.
mod handles;
mod wire;

#[cfg(test)]
mod properties;

use super::{INVALID_ARGUMENT, InteropBuffer, OK, PANIC};
use std::{
    ffi::{CStr, c_char},
    panic::{AssertUnwindSafe, catch_unwind},
    ptr, slice,
    sync::Arc,
};
#[cfg(next_sdk)]
#[path = "../contract/next-sdk.rs"]
mod api;
#[cfg(not(next_sdk))]
use terminal_engine_bindings as api;
use wire::{Decode, Decoder, Encode, Encoder, WireResult};

include!(concat!(env!("OUT_DIR"), "/dispatch.rs"));
const SCHEMA: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/schema.json"));

type EventFn = extern "C" fn(u64, u64, *const u8, usize);

type CallResult<T> = Result<T, CallError>;

struct CallError {
    status: u32,
    message: String,
}

impl From<String> for CallError {
    fn from(message: String) -> Self {
        Self {
            status: INVALID_ARGUMENT,
            message,
        }
    }
}

impl CallError {
    fn encoding(message: String) -> Self {
        Self {
            status: PANIC,
            message: format!(
                "SDK result encoding failed: {message}; the operation may have completed; do not replay input"
            ),
        }
    }
}

struct Listener {
    context: u64,
    callback: EventFn,
}

impl api::EventListener for Listener {
    fn on_event(&self, sequence: u64, event: api::Event) {
        let mut out = Encoder::default();
        // Events contain only bounded PTY reads and scalar values, never handles.
        event.encode(&mut out).expect("bounded SDK event");
        (self.callback)(self.context, sequence, out.bytes.as_ptr(), out.bytes.len());
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        (self.callback)(self.context, 0, ptr::null(), 0);
    }
}

// A successful result and a typed error both transfer their encoded buffer.
unsafe fn respond(
    out: *mut InteropBuffer,
    operation: impl FnOnce() -> CallResult<(u32, Encoder)>,
) -> u32 {
    if out.is_null() {
        return INVALID_ARGUMENT;
    }
    let (status, bytes) = match catch_unwind(AssertUnwindSafe(|| {
        let (status, result) = operation()?;
        result.handles.publish().map_err(CallError::encoding)?;
        Ok::<_, CallError>((status, result.bytes))
    })) {
        Ok(Ok(reply)) => reply,
        Ok(Err(error)) => (error.status, error.message.into_bytes()),
        Err(_) => (
            PANIC,
            b"Rust panic in native SDK; the operation may have completed; do not replay input"
                .to_vec(),
        ),
    };
    unsafe { out.write(InteropBuffer::owned(bytes)) };
    status
}

/// # Safety
/// `out` must be writable and exclusive. See terminal-engine-interop.h.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn te_sdk_schema(out: *mut InteropBuffer) -> u32 {
    unsafe {
        respond(out, || {
            Ok((
                OK,
                Encoder {
                    bytes: SCHEMA.to_vec(),
                    ..Default::default()
                },
            ))
        })
    }
}

/// # Safety
/// The method, input, output and callback must satisfy terminal-engine-interop.h.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn te_sdk_call(
    method: *const c_char,
    args: *const u8,
    len: usize,
    context: u64,
    callback: Option<EventFn>,
    out: *mut InteropBuffer,
) -> u32 {
    let listener = callback.map(|callback| Listener { context, callback });
    unsafe {
        respond(out, move || {
            if method.is_null() || (context != 0 && listener.is_none()) {
                return Err("missing method or listener".to_owned().into());
            }
            let name = CStr::from_ptr(method).to_str().map_err(|e| e.to_string())?;
            let bytes = if len == 0 {
                &[]
            } else if args.is_null() || len > isize::MAX as usize {
                return Err("invalid argument buffer".to_owned().into());
            } else {
                slice::from_raw_parts(args, len)
            };
            let mut result = Encoder::default();
            let listener = listener.map(|v| Box::new(v) as Box<dyn api::EventListener>);
            let status = dispatch(name, &mut Decoder(bytes), listener, &mut result)?;
            Ok((status, result))
        })
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn te_sdk_release(handle: u64) -> u32 {
    match catch_unwind(|| handles::release(handle)) {
        Ok(true) => OK,
        Ok(false) => INVALID_ARGUMENT,
        Err(_) => PANIC,
    }
}
