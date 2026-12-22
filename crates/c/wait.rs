//! One owned reference per C handle. A wait never borrows its session.
use super::{
    InteropBuffer, InteropObservation, InteropSession, Result, binding, borrow_session, boundary,
    require, text,
};
use std::{ffi::c_char, ptr, sync::Arc};
use terminal_engine_bindings::{Session, WaitOperation};

unsafe fn start(
    session: *const InteropSession,
    out: *mut *const WaitOperation,
    error: *mut InteropBuffer,
    begin: impl FnOnce(&Session) -> Result<Arc<WaitOperation>>,
) -> u32 {
    unsafe {
        if !out.is_null() {
            out.write(ptr::null());
        }
        boundary(error, || {
            require(!out.is_null(), "wait output pointer is NULL")?;
            out.write(Arc::into_raw(begin(borrow_session(session)?)?));
            Ok(())
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn te_interop_wait_text_start(
    session: *const InteropSession,
    expected: *const c_char,
    timeout_ms: u32,
    out: *mut *const WaitOperation,
    error: *mut InteropBuffer,
) -> u32 {
    unsafe {
        start(session, out, error, |session| {
            session
                .wait_text(text(expected)?, timeout_ms)
                .map_err(binding)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn te_interop_wait_exit_start(
    session: *const InteropSession,
    timeout_ms: u32,
    out: *mut *const WaitOperation,
    error: *mut InteropBuffer,
) -> u32 {
    unsafe {
        start(session, out, error, |session| {
            session.wait_exit(timeout_ms).map_err(binding)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn te_interop_wait_result(
    wait: *const WaitOperation,
    out: *mut InteropObservation,
    error: *mut InteropBuffer,
) -> u32 {
    unsafe {
        boundary(error, || {
            require(!wait.is_null(), "wait pointer is NULL")?;
            require(!out.is_null(), "observation output pointer is NULL")?;
            out.write((*wait).result().map_err(binding)?.into());
            Ok(())
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn te_interop_wait_cancel(
    wait: *const WaitOperation,
    error: *mut InteropBuffer,
) -> u32 {
    unsafe {
        boundary(error, || {
            require(!wait.is_null(), "wait pointer is NULL")?;
            (*wait).cancel();
            Ok(())
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn te_interop_wait_free(
    wait: *const WaitOperation,
    error: *mut InteropBuffer,
) -> u32 {
    unsafe {
        boundary(error, || {
            require(!wait.is_null(), "wait pointer is NULL")?;
            drop(Arc::from_raw(wait));
            Ok(())
        })
    }
}
