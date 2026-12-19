use serde::Deserialize;
use terminal_engine::{KeyAction, KeyInput, MouseInput, PhysicalKey, Session};

/// Browser events carry intent; only the native terminal encoder produces PTY bytes.
#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum BrowserInput {
    Text {
        text: String,
    },
    Key {
        code: String,
        key: String,
        action: KeyAction,
        #[serde(default)]
        modifiers: u32,
        #[serde(default)]
        consumed_modifiers: u32,
        #[serde(default)]
        text: String,
    },
    Paste {
        text: String,
        reviewed_bracketed: bool,
    },
    Mouse {
        action: String,
        button: String,
        column: u32,
        row: u32,
        column_fraction: f64,
        row_fraction: f64,
        #[serde(default)]
        modifiers: u32,
    },
}

pub fn encode(session: &mut Session, input: BrowserInput) -> terminal_engine::Result<()> {
    let max_bytes = crate::MAX_INPUT_BYTES;
    match input {
        BrowserInput::Text { text } => {
            bounded(&text, max_bytes)?;
            session.commit_text(&text)
        }
        BrowserInput::Key {
            code,
            key,
            action,
            modifiers,
            consumed_modifiers,
            text,
        } => {
            bounded(&text, max_bytes)?;
            if code.len() > 64 || key.len() > 64 {
                return Err(terminal_engine::Error::new(
                    terminal_engine::ErrorKind::InvalidInput,
                    "keyboard label exceeds 64 bytes",
                ));
            }
            let physical_key = physical_key(if code.is_empty() { &key } else { &code });
            // A modified layout character is not an unshifted codepoint.
            let unshifted_codepoint = if modifiers & 15 == 0 {
                let mut chars = key.chars();
                chars.next().filter(|_| chars.next().is_none())
            } else {
                None
            };
            session.keyboard(KeyInput {
                action,
                physical_key,
                modifiers,
                consumed_modifiers,
                unshifted_codepoint,
                text,
                composing: false,
            })
        }
        BrowserInput::Paste {
            text,
            reviewed_bracketed,
        } => {
            bounded(
                &text,
                max_bytes.saturating_sub(if reviewed_bracketed { 12 } else { 0 }),
            )?;
            if session.input_modes()?.bracketed_paste != reviewed_bracketed {
                return Err(terminal_engine::Error::new(
                    terminal_engine::ErrorKind::InvalidInput,
                    "paste mode changed; review and approve the paste again",
                ));
            }
            session.paste(text.as_bytes())
        }
        BrowserInput::Mouse {
            action,
            button,
            column,
            row,
            column_fraction,
            row_fraction,
            modifiers,
        } => session.mouse(MouseInput {
            action,
            button,
            column,
            row,
            column_fraction,
            row_fraction,
            modifiers,
        }),
    }
}

fn bounded(text: &str, max_bytes: usize) -> terminal_engine::Result<()> {
    if text.len() > max_bytes {
        return Err(terminal_engine::Error::new(
            terminal_engine::ErrorKind::LimitExceeded,
            "input exceeds byte limit",
        ));
    }
    Ok(())
}

fn physical_key(code: &str) -> PhysicalKey {
    macro_rules! keys {
        ($($name:ident => $key:ident),* $(,)?) => {
            match code { $(stringify!($name) => PhysicalKey::$key,)* _ => PhysicalKey::Unidentified }
        };
    }
    keys! {
        KeyA => A, KeyB => B, KeyC => C, KeyD => D, KeyE => E, KeyF => F, KeyG => G,
        KeyH => H, KeyI => I, KeyJ => J, KeyK => K, KeyL => L, KeyM => M, KeyN => N,
        KeyO => O, KeyP => P, KeyQ => Q, KeyR => R, KeyS => S, KeyT => T, KeyU => U,
        KeyV => V, KeyW => W, KeyX => X, KeyY => Y, KeyZ => Z,
        Backquote => Backquote, Backslash => Backslash, BracketLeft => BracketLeft,
        BracketRight => BracketRight, Comma => Comma, Digit0 => Digit0, Digit1 => Digit1,
        Digit2 => Digit2, Digit3 => Digit3, Digit4 => Digit4, Digit5 => Digit5,
        Digit6 => Digit6, Digit7 => Digit7, Digit8 => Digit8, Digit9 => Digit9,
        Equal => Equal, IntlBackslash => IntlBackslash, IntlRo => IntlRo, IntlYen => IntlYen,
        Minus => Minus, Period => Period, Quote => Quote, Semicolon => Semicolon, Slash => Slash,
        AltLeft => AltLeft, AltRight => AltRight, Backspace => Backspace, CapsLock => CapsLock,
        ContextMenu => ContextMenu, ControlLeft => ControlLeft, ControlRight => ControlRight,
        Enter => Enter, MetaLeft => MetaLeft, MetaRight => MetaRight, ShiftLeft => ShiftLeft,
        ShiftRight => ShiftRight, Space => Space, Tab => Tab, Convert => Convert,
        KanaMode => KanaMode, NonConvert => NonConvert, Delete => Delete, End => End,
        Help => Help, Home => Home, Insert => Insert, PageDown => PageDown, PageUp => PageUp,
        ArrowDown => ArrowDown, ArrowLeft => ArrowLeft, ArrowRight => ArrowRight, ArrowUp => ArrowUp,
        NumLock => NumLock, Numpad0 => Numpad0, Numpad1 => Numpad1, Numpad2 => Numpad2,
        Numpad3 => Numpad3, Numpad4 => Numpad4, Numpad5 => Numpad5, Numpad6 => Numpad6,
        Numpad7 => Numpad7, Numpad8 => Numpad8, Numpad9 => Numpad9, NumpadAdd => NumpadAdd,
        NumpadBackspace => NumpadBackspace, NumpadClear => NumpadClear,
        NumpadClearEntry => NumpadClearEntry, NumpadComma => NumpadComma,
        NumpadDecimal => NumpadDecimal, NumpadDivide => NumpadDivide, NumpadEnter => NumpadEnter,
        NumpadEqual => NumpadEqual, NumpadMultiply => NumpadMultiply, NumpadSubtract => NumpadSubtract,
        Escape => Escape, F1 => F1, F2 => F2, F3 => F3, F4 => F4, F5 => F5, F6 => F6,
        F7 => F7, F8 => F8, F9 => F9, F10 => F10, F11 => F11, F12 => F12,
        F13 => F13, F14 => F14, F15 => F15, F16 => F16, F17 => F17, F18 => F18,
        F19 => F19, F20 => F20, F21 => F21, F22 => F22, F23 => F23, F24 => F24,
        PrintScreen => PrintScreen, ScrollLock => ScrollLock, Pause => Pause,
    }
}
