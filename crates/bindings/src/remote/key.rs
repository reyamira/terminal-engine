pub use terminal_engine::{KeyAction, PhysicalKey};

/// Committed text must exclude control characters and preedit overlays.
pub struct KeyInput {
    pub action: KeyAction,
    pub physical_key: PhysicalKey,
    /// Shift=1, Ctrl=2, Alt=4, Super=8, CapsLock=16, NumLock=32.
    /// Side bits are Shift=64, Ctrl=128, Alt=256, Super=512.
    pub modifiers: u32,
    pub consumed_modifiers: u32,
    /// An optional Unicode scalar value, before keyboard-layout shifting.
    pub unshifted_codepoint: Option<u32>,
    pub text: String,
    pub composing: bool,
}

impl KeyInput {
    pub(crate) fn native(self) -> std::result::Result<terminal_engine::KeyInput, String> {
        let unshifted_codepoint = self
            .unshifted_codepoint
            .map(|value| {
                char::from_u32(value)
                    .ok_or_else(|| "unshifted codepoint must be a Unicode scalar".to_owned())
            })
            .transpose()?;
        Ok(terminal_engine::KeyInput {
            action: self.action,
            physical_key: self.physical_key,
            modifiers: self.modifiers,
            consumed_modifiers: self.consumed_modifiers,
            unshifted_codepoint,
            text: self.text,
            composing: self.composing,
        })
    }
}
