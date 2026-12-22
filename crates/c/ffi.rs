//! Local PTY entry points for the native SDK.
//! Both the direct entry points and the schema-driven SDK share the same owners.
use std::{
    ffi::{CStr, c_char},
    panic::{AssertUnwindSafe, catch_unwind},
    ptr, slice,
    sync::Arc,
};
use terminal_engine_bindings::{BindingError, Observation, Session};

#[path = "schema-compat.rs"]
mod schema_compat;
mod sdk;
mod wait;

const OK: u32 = 0;
const ENGINE_ERROR: u32 = 1;
const INVALID_ARGUMENT: u32 = 2;
const TIMED_OUT: u32 = 3;
const CLOSED: u32 = 4;
const PANIC: u32 = 5;
const CANCELLED: u32 = 6;
const ALREADY_COMPLETED: u32 = 7;
const BUSY: u32 = 8;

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
        BindingError::Cancelled => CANCELLED,
        BindingError::AlreadyCompleted => ALREADY_COMPLETED,
        BindingError::Busy => BUSY,
        _ => ENGINE_ERROR,
    };
    (code, error.to_string())
}

// Pointer validity and exclusive output access remain the C caller's contract.
// This catches Rust unwinding, not invalid pointers, allocator aborts or UB.
unsafe fn boundary(error: *mut InteropBuffer, operation: impl FnOnce() -> Result<()>) -> u32 {
    if error.is_null() {
        return INVALID_ARGUMENT;
    }
    unsafe { error.write(InteropBuffer::empty()) };
    let failure = match catch_unwind(AssertUnwindSafe(operation)) {
        Ok(Ok(())) => return OK,
        Ok(Err(failure)) => failure,
        Err(_) => (PANIC, "Rust panic in native SDK".to_owned()),
    };
    unsafe { error.write(InteropBuffer::owned(failure.1.into_bytes())) };
    failure.0
}

unsafe fn text(value: *const c_char) -> Result<String> {
    require(!value.is_null(), "string pointer is NULL")?;
    unsafe { CStr::from_ptr(value) }
        .to_str()
        .map(str::to_owned)
        .map_err(|error| (INVALID_ARGUMENT, error.to_string()))
}

fn require(valid: bool, detail: &str) -> Result<()> {
    if valid {
        Ok(())
    } else {
        Err((INVALID_ARGUMENT, detail.to_owned()))
    }
}

unsafe fn borrow_session<'a>(value: *const InteropSession) -> Result<&'a Session> {
    unsafe { value.as_ref() }
        .map(|value| value.0.as_ref())
        .ok_or_else(|| (INVALID_ARGUMENT, "session pointer is NULL".to_owned()))
}

/// Runtime ABI revision: direct ABI 1.1 plus the SDK extension introduced in 1.2.
#[unsafe(no_mangle)]
pub extern "C" fn te_interop_abi_version() -> u32 {
    0x0001_0002 + u32::from(cfg!(next_sdk))
}

/// # Safety
/// Input and error storage must satisfy terminal-engine-interop.h.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn te_sdk_validate(
    schema: *const u8,
    len: usize,
    error: *mut InteropBuffer,
) -> u32 {
    unsafe {
        boundary(error, || {
            require(
                len <= isize::MAX as usize,
                "schema exceeds the addressable size",
            )?;
            require(len == 0 || !schema.is_null(), "schema buffer is NULL")?;
            let bytes = if len == 0 {
                &[]
            } else {
                slice::from_raw_parts(schema, len)
            };
            schema_compat::validate(bytes)
        })
    }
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
    if !out.is_null() {
        unsafe { out.write(ptr::null_mut()) };
    }
    unsafe {
        boundary(error, || {
            require(!out.is_null(), "session output pointer is NULL")?;
            let program = text(program)?;
            require(
                argument_count <= isize::MAX as usize / std::mem::size_of::<*const c_char>(),
                "argument array exceeds the addressable size",
            )?;
            require(
                argument_count == 0 || !arguments.is_null(),
                "argument array is NULL",
            )?;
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
            require(
                !start.is_null() && !end.is_null(),
                "receipt output pointer is NULL",
            )?;
            let session = borrow_session(session)?;
            require(
                len <= isize::MAX as usize,
                "input exceeds the addressable size",
            )?;
            require(len == 0 || !bytes.is_null(), "input buffer is NULL")?;
            let bytes = if len == 0 {
                Vec::new()
            } else {
                slice::from_raw_parts(bytes, len).to_vec()
            };
            let receipt = session.send(bytes, None).map_err(binding)?;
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
            borrow_session(session)?
                .resize(columns, rows)
                .map_err(binding)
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
            require(!out.is_null(), "observation output pointer is NULL")?;
            let observation = borrow_session(session)?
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
            require(!out.is_null(), "observation output pointer is NULL")?;
            let observation = borrow_session(session)?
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
            require(!out.is_null(), "observation output pointer is NULL")?;
            out.write(borrow_session(session)?.observe().map_err(binding)?.into());
            Ok(())
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn te_interop_shutdown(
    session: *const InteropSession,
    error: *mut InteropBuffer,
) -> u32 {
    unsafe {
        boundary(error, || {
            borrow_session(session)?.shutdown().map_err(binding)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn te_interop_session_free(
    session: *mut InteropSession,
    error: *mut InteropBuffer,
) -> u32 {
    unsafe {
        boundary(error, || {
            require(!session.is_null(), "session pointer is NULL")?;
            let session = Box::from_raw(session);
            let result = session.0.shutdown().map_err(binding);
            drop(session);
            result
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
