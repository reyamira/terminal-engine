pub use libghostty_vt::effect::{
    ClipboardContent, ClipboardLocation, ClipboardReadError, ClipboardWriteError,
};

/// OS clipboard access runs synchronously on the session owner thread.
/// Implementations must return the actual operation result before returning.
pub trait ClipboardProvider {
    fn read(
        &mut self,
        location: ClipboardLocation,
        mimes: &[&[u8]],
        list: bool,
    ) -> std::result::Result<ClipboardReadData, ClipboardReadError>;
    fn write(
        &mut self,
        location: ClipboardLocation,
        contents: &[ClipboardContent<'_>],
    ) -> std::result::Result<(), ClipboardWriteError>;
}

pub struct ClipboardRepresentation {
    pub mime: Vec<u8>,
    pub data: Vec<u8>,
}

#[derive(Default)]
pub struct ClipboardReadData {
    pub contents: Vec<ClipboardRepresentation>,
    pub available_mimes: Vec<Vec<u8>>,
}
