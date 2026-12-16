use super::super::Session;
use crate::{
    Result,
    model::{InputCursor, InputModes, KittyKeyboardFlags},
};
use libghostty_vt::{mode::Mode, screen::Screen};

impl Session {
    /// Read application-negotiated modes directly from Ghostty without changing terminal state.
    /// Replay and exited sessions retain their terminal modes. Host encoder overrides are excluded.
    pub fn input_modes(&self) -> Result<InputModes> {
        Ok(InputModes {
            cursor_keys: self.terminal.mode(Mode::DECCKM)?,
            keypad_keys: self.terminal.mode(Mode::KEYPAD_KEYS)?,
            backarrow_key: self.terminal.mode(Mode::BACKARROW_KEY_MODE)?,
            numlock_keypad: self.terminal.mode(Mode::NUMLOCK_KEYPAD)?,
            alt_esc_prefix: self.terminal.mode(Mode::ALT_ESC_PREFIX)?,
            alt_sends_esc: self.terminal.mode(Mode::ALT_SENDS_ESC)?,
            x10_mouse: self.terminal.mode(Mode::X10_MOUSE)?,
            normal_mouse: self.terminal.mode(Mode::NORMAL_MOUSE)?,
            button_mouse: self.terminal.mode(Mode::BUTTON_MOUSE)?,
            any_mouse: self.terminal.mode(Mode::ANY_MOUSE)?,
            mouse_tracking: self.terminal.is_mouse_tracking()?,
            utf8_mouse: self.terminal.mode(Mode::UTF8_MOUSE)?,
            sgr_mouse: self.terminal.mode(Mode::SGR_MOUSE)?,
            urxvt_mouse: self.terminal.mode(Mode::URXVT_MOUSE)?,
            sgr_pixels_mouse: self.terminal.mode(Mode::SGR_PIXELS_MOUSE)?,
            focus_events: self.terminal.mode(Mode::FOCUS_EVENT)?,
            bracketed_paste: self.terminal.mode(Mode::BRACKETED_PASTE)?,
            alternate_scroll: self.terminal.mode(Mode::ALT_SCROLL)?,
            alternate_screen: self.terminal.active_screen()? == Screen::Alternate,
            kitty_keyboard: KittyKeyboardFlags::from_bits_retain(
                self.terminal.kitty_keyboard_flags()?.bits(),
            ),
            cursor: self.input_cursor()?,
        })
    }

    /// Read active-area cursor metadata, not the viewport-clipped render cursor.
    pub fn input_cursor(&self) -> Result<InputCursor> {
        Ok(InputCursor {
            column: self.terminal.cursor_x()?,
            row: self.terminal.cursor_y()?,
            visible: self.terminal.is_cursor_visible()?,
            blinking: self.terminal.mode(Mode::CURSOR_BLINKING)?,
            pending_wrap: self.terminal.is_cursor_pending_wrap()?,
            at_prompt: self.terminal.is_cursor_at_prompt()?,
        })
    }
}

#[cfg(test)]
mod tests;
