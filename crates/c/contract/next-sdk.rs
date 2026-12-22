//! The upgrade fixture uses the production generator, allocator and validator.
pub use terminal_engine_bindings::*;

pub struct NextSdkRecord {
    pub value: u32,
}

pub fn next_sdk_method() -> NextSdkRecord {
    NextSdkRecord {
        value: crate::te_interop_abi_version(),
    }
}
