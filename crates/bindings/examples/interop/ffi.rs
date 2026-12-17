//! Reference adapter, not a supported or version-stable engine ABI.
//! This uses public Rust APIs, never UniFFI's generated symbols or wire format.
use std::{
    ffi::{CStr, c_char},
    panic::{AssertUnwindSafe, catch_unwind},
    ptr, slice,
    sync::Arc,
};
use terminal_engine_bindings::{BindingError, Observation, Session};

const OK: u32 = 0;
const ENGINE_ERROR: u32 = 1;
const INVALID_ARGUMENT: u32 = 2;
const TIMED_OUT: u32 = 3;
const CLOSED: u32 = 4;
const PANIC: u32 = 5;

type Result<T, E = (u32, String)> = std::result::Result<T, E>;

pub struct InteropSession(Arc<Session>);

#[repr(C)]
pub struct InteropBuffer {
    data: *mut u8,
    len: usize,
}

impl InteropBuffer {
    fn empty() -> Self {
        Self {
            data: ptr::null_mut(),
            len: 0,
        }
    }

    fn owned(bytes: Vec<u8>) -> Self {
        if bytes.is_empty() {
            return Self::empty();
        }
        let bytes = Box::into_raw(bytes.into_boxed_slice());
        Self {
            data: bytes.cast(),
            len: bytes.len(),
        }
    }
}

#[repr(C)]
pub struct InteropObservation {
    text: InteropBuffer,
    revision: u64,
    columns: u32,
    rows: u32,
    alive: u8,
    output_drained: u8,
    has_exit_code: u8,
    exit_code: i32,
}

impl From<Observation> for InteropObservation {
    fn from(value: Observation) -> Self {
        Self {
            text: InteropBuffer::owned(value.text.into_bytes()),
            revision: value.revision,
            columns: value.columns,
            rows: value.rows,
            alive: u8::from(value.alive),
            output_drained: u8::from(value.output_drained),
            has_exit_code: u8::from(value.exit_code.is_some()),
            exit_code: value.exit_code.unwrap_or_default(),
        }
    }
}

fn binding(error: BindingError) -> (u32, String) {
    let code = match error {
        BindingError::TimedOut => TIMED_OUT,
        BindingError::Closed => CLOSED,
        _ => ENGINE_ERROR,
    };
    (code, error.to_string())
}

// Pointer validity and exclusive output access remain the C caller's contract.
// This catches Rust unwinding, not invalid pointers, allocator aborts or UB.
unsafe fn boundary(error: *mut InteropBuffer, operation: impl FnOnce() -> Result<()>) -> u32 {
    unsafe { error.write(InteropBuffer::empty()) };
    let failure = match catch_unwind(AssertUnwindSafe(operation)) {
        Ok(Ok(())) => return OK,
        Ok(Err(failure)) => failure,
        Err(_) => (PANIC, "Rust panic in experimental adapter".to_owned()),
    };
    unsafe { error.write(InteropBuffer::owned(failure.1.into_bytes())) };
    failure.0
}

unsafe fn text(value: *const c_char) -> Result<String> {
    unsafe { CStr::from_ptr(value) }
        .to_str()
        .map(str::to_owned)
        .map_err(|error| (INVALID_ARGUMENT, error.to_string()))
}

/// All exported pointer contracts are specified in terminal-engine-interop.h.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn te_interop_spawn(
    program: *const c_char,
    arguments: *const *const c_char,
    argument_count: usize,
    columns: u32,
    rows: u32,
    out: *mut *mut InteropSession,
    error: *mut InteropBuffer,
) -> u32 {
    unsafe { out.write(ptr::null_mut()) };
    unsafe {
        boundary(error, || {
            let program = text(program)?;
            let arguments = if argument_count == 0 {
                Vec::new()
            } else {
                slice::from_raw_parts(arguments, argument_count)
                    .iter()
                    .map(|value| text(*value))
                    .collect::<Result<Vec<_>>>()?
            };
            let session =
                Session::spawn(program, arguments, columns, rows, None).map_err(binding)?;
            out.write(Box::into_raw(Box::new(InteropSession(session))));
            Ok(())
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn te_interop_send(
    session: *const InteropSession,
    bytes: *const u8,
    len: usize,
    start: *mut u64,
    end: *mut u64,
    error: *mut InteropBuffer,
) -> u32 {
    unsafe {
        boundary(error, || {
            let bytes = if len == 0 {
                Vec::new()
            } else {
                slice::from_raw_parts(bytes, len).to_vec()
            };
            let receipt = (*session).0.send(bytes, None).map_err(binding)?;
            start.write(receipt.start());
            end.write(receipt.end());
            Ok(())
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn te_interop_resize(
    session: *const InteropSession,
    columns: u32,
    rows: u32,
    error: *mut InteropBuffer,
) -> u32 {
    unsafe {
        boundary(error, || {
            (*session).0.resize(columns, rows).map_err(binding)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn te_interop_wait_text(
    session: *const InteropSession,
    expected: *const c_char,
    timeout_ms: u32,
    out: *mut InteropObservation,
    error: *mut InteropBuffer,
) -> u32 {
    unsafe {
        boundary(error, || {
            let observation = (*session)
                .0
                .wait_text(text(expected)?, timeout_ms)
                .map_err(binding)?
                .result()
                .map_err(binding)?;
            out.write(observation.into());
            Ok(())
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn te_interop_wait_exit(
    session: *const InteropSession,
    timeout_ms: u32,
    out: *mut InteropObservation,
    error: *mut InteropBuffer,
) -> u32 {
    unsafe {
        boundary(error, || {
            let observation = (*session)
                .0
                .wait_exit(timeout_ms)
                .map_err(binding)?
                .result()
                .map_err(binding)?;
            out.write(observation.into());
            Ok(())
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn te_interop_observe(
    session: *const InteropSession,
    out: *mut InteropObservation,
    error: *mut InteropBuffer,
) -> u32 {
    unsafe {
        boundary(error, || {
            out.write((*session).0.observe().map_err(binding)?.into());
            Ok(())
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn te_interop_shutdown(
    session: *const InteropSession,
    error: *mut InteropBuffer,
) -> u32 {
    unsafe { boundary(error, || (*session).0.shutdown().map_err(binding)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn te_interop_session_free(
    session: *mut InteropSession,
    error: *mut InteropBuffer,
) -> u32 {
    unsafe {
        boundary(error, || {
            drop(Box::from_raw(session));
            Ok(())
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn te_interop_buffer_free(buffer: InteropBuffer) {
    if !buffer.data.is_null() {
        unsafe {
            drop(Box::from_raw(ptr::slice_from_raw_parts_mut(
                buffer.data,
                buffer.len,
            )))
        };
    }
}
