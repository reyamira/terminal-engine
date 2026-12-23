//! Native input encoding for the small module. The WebGPU module uses the same
//! encoders through its engine session.
use crate::{
    state::{KeyEvent, MouseEvent, Result},
    terminal::{Terminal, check, input},
};
use libghostty_vt_sys as ffi;
use std::ptr;

/// Created with the first input event. Replay and output-only views never need it.
pub struct Encoders {
    key: ffi::KeyEncoder,
    key_event: ffi::KeyEvent,
    mouse: ffi::MouseEncoder,
    mouse_event: ffi::MouseEvent,
    /// Pressed buttons, one bit each.
    buttons: u8,
    encoded: Vec<u8>,
}

impl Encoders {
    fn new() -> Result<Self> {
        let mut this = Self {
            key: ptr::null_mut(),
            key_event: ptr::null_mut(),
            mouse: ptr::null_mut(),
            mouse_event: ptr::null_mut(),
            buttons: 0,
            encoded: Vec::with_capacity(128),
        };
        // Each constructor stores only its owned handle. Drop handles partial failure.
        unsafe {
            check(ffi::ghostty_key_encoder_new(ptr::null(), &mut this.key))?;
            check(ffi::ghostty_key_event_new(ptr::null(), &mut this.key_event))?;
            check(ffi::ghostty_mouse_encoder_new(ptr::null(), &mut this.mouse))?;
            check(ffi::ghostty_mouse_event_new(
                ptr::null(),
                &mut this.mouse_event,
            ))?;
            check(ffi::ghostty_mouse_encoder_set(
                this.mouse,
                ffi::MouseEncoderOption::TRACK_LAST_CELL,
                input(&true),
            ))?;
        }
        Ok(this)
    }
}

impl Drop for Encoders {
    fn drop(&mut self) {
        unsafe {
            if !self.key.is_null() {
                ffi::ghostty_key_encoder_free(self.key);
            }
            if !self.key_event.is_null() {
                ffi::ghostty_key_event_free(self.key_event);
            }
            if !self.mouse.is_null() {
                ffi::ghostty_mouse_encoder_free(self.mouse);
            }
            if !self.mouse_event.is_null() {
                ffi::ghostty_mouse_event_free(self.mouse_event);
            }
        }
    }
}

/// Replace `encoded` with the output of a native encoder, which reports the size it needs.
fn encode(
    encoded: &mut Vec<u8>,
    call: impl Fn(*mut u8, usize, *mut usize) -> ffi::Result::Type,
) -> Result<&[u8]> {
    encoded.clear();
    let mut written = 0;
    let mut code = call(encoded.as_mut_ptr(), encoded.capacity(), &mut written);
    if code == ffi::Result::OUT_OF_SPACE {
        encoded.reserve(written);
        code = call(encoded.as_mut_ptr(), encoded.capacity(), &mut written);
    }
    check(code)?;
    // A successful call initializes exactly `written` bytes.
    unsafe { encoded.set_len(written) };
    Ok(encoded)
}

impl Terminal {
    fn encoders(encoders: &mut Option<Encoders>) -> Result<&mut Encoders> {
        if encoders.is_none() {
            *encoders = Some(Encoders::new()?);
        }
        Ok(encoders.as_mut().expect("created above"))
    }

    pub fn bracketed_paste(&self) -> Result<bool> {
        self.mode(2004)
    }

    pub fn encode_key(&mut self, event: KeyEvent<'_>) -> Result<&[u8]> {
        if event.text.bytes().any(|byte| byte.is_ascii_control()) {
            return Err("keyboard text must not contain C0 or DEL".into());
        }
        let action = match event.action {
            "press" => ffi::KeyAction::PRESS,
            "repeat" => ffi::KeyAction::REPEAT,
            "release" => ffi::KeyAction::RELEASE,
            _ => return Err("key action must be press, repeat, or release".into()),
        };
        let this = Self::encoders(&mut self.encoders)?;
        let native = this.key_event;
        let text = ffi::String {
            ptr: event.text.as_ptr(),
            len: event.text.len(),
        };
        // The event borrows `text` only until the encoder returns.
        unsafe {
            check(ffi::ghostty_key_event_set_action(native, action))?;
            check(ffi::ghostty_key_event_set_key(native, event.key))?;
            check(ffi::ghostty_key_event_set_mods(native, event.modifiers))?;
            check(ffi::ghostty_key_event_set_consumed_mods(
                native,
                event.consumed_modifiers,
            ))?;
            check(ffi::ghostty_key_event_set_unshifted_codepoint(
                native,
                event.unshifted_codepoint.map_or(0, u32::from),
            ))?;
            check(ffi::ghostty_key_event_set_utf8(native, text))?;
            check(ffi::ghostty_key_encoder_set_from_terminal(
                this.key,
                self.terminal,
            ))?;
            let result = encode(&mut this.encoded, |buffer, len, written| {
                ffi::ghostty_key_encoder_encode(this.key, native, buffer, len, written)
            });
            let empty = ffi::String {
                ptr: ptr::null(),
                len: 0,
            };
            check(ffi::ghostty_key_event_set_utf8(native, empty))?;
            result
        }
    }

    pub fn encode_mouse(&mut self, event: MouseEvent<'_>) -> Result<&[u8]> {
        let [x, y] = event.fraction;
        if !(0.0..1.0).contains(&x) || !(0.0..1.0).contains(&y) {
            return Err("mouse fractions must be from 0.0 inclusive to 1.0 exclusive".into());
        }
        let action = match event.action {
            "press" => ffi::MouseAction::PRESS,
            "release" => ffi::MouseAction::RELEASE,
            "move" => ffi::MouseAction::MOTION,
            _ => return Err("mouse action must be press, release, or move".into()),
        };
        let (button, bit) = match event.button {
            "none" => (None, 0),
            "left" => (Some(ffi::MouseButton::LEFT), 1),
            "middle" => (Some(ffi::MouseButton::MIDDLE), 2),
            "right" => (Some(ffi::MouseButton::RIGHT), 4),
            "wheel_up" => (Some(ffi::MouseButton::FOUR), 0),
            "wheel_down" => (Some(ffi::MouseButton::FIVE), 0),
            "wheel_left" => (Some(ffi::MouseButton::SIX), 0),
            "wheel_right" => (Some(ffi::MouseButton::SEVEN), 0),
            _ => return Err("unknown mouse button".into()),
        };
        // A terminal without options has no cell size, but reports still need one.
        let cell_width = self.size.cell_width.max(1);
        let cell_height = self.size.cell_height.max(1);
        let mut size = ffi::sized!(ffi::MouseEncoderSize);
        size.screen_width = u32::from(self.size.columns) * cell_width;
        size.screen_height = u32::from(self.size.rows) * cell_height;
        size.cell_width = cell_width;
        size.cell_height = cell_height;
        let position = ffi::MousePosition {
            x: ((f64::from(event.column) + x) * f64::from(cell_width)) as f32,
            y: ((f64::from(event.row) + y) * f64::from(cell_height)) as f32,
        };
        let this = Self::encoders(&mut self.encoders)?;
        let native = this.mouse_event;
        unsafe {
            check(ffi::ghostty_mouse_event_set_action(native, action))?;
            check(match button {
                Some(button) => ffi::ghostty_mouse_event_set_button(native, button),
                None => ffi::ghostty_mouse_event_clear_button(native),
            })?;
            check(ffi::ghostty_mouse_event_set_mods(native, event.modifiers))?;
            check(ffi::ghostty_mouse_event_set_position(native, position))?;
            check(ffi::ghostty_mouse_encoder_set_from_terminal(
                this.mouse,
                self.terminal,
            ))?;
            check(ffi::ghostty_mouse_encoder_set(
                this.mouse,
                ffi::MouseEncoderOption::ANY_BUTTON_PRESSED,
                input(&(this.buttons != 0)),
            ))?;
            check(ffi::ghostty_mouse_encoder_set(
                this.mouse,
                ffi::MouseEncoderOption::SIZE,
                input(&size),
            ))?;
        }
        match action {
            ffi::MouseAction::PRESS => this.buttons |= bit,
            ffi::MouseAction::RELEASE => this.buttons &= !bit,
            _ => {}
        }
        encode(&mut this.encoded, |buffer, len, written| unsafe {
            ffi::ghostty_mouse_encoder_encode(this.mouse, native, buffer, len, written)
        })
    }

    pub fn encode_paste(&mut self, text: &mut [u8], reviewed_bracketed: bool) -> Result<&[u8]> {
        if self.bracketed_paste()? != reviewed_bracketed {
            return Err("paste mode changed; review and approve the paste again".into());
        }
        let this = Self::encoders(&mut self.encoders)?;
        // Reserve the bracketed frame too, so the native encoder runs once.
        this.encoded.clear();
        this.encoded.reserve(text.len() + 12);
        let (data, data_len) = (text.as_mut_ptr(), text.len());
        encode(&mut this.encoded, |buffer, len, written| unsafe {
            ffi::ghostty_paste_encode(
                data.cast(),
                data_len,
                reviewed_bracketed,
                buffer,
                len,
                written,
            )
        })
    }
}
