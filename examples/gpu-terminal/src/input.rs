use terminal_engine::{KeyAction, KeyInput, PhysicalKey as EngineKey, Session};
use winit::{
    event::{ElementState, KeyEvent},
    keyboard::{Key, KeyCode, ModifiersState, PhysicalKey},
};
pub fn commit(session: &mut Session, text: String) -> terminal_engine::Result<()> {
    session.keyboard(KeyInput {
        action: KeyAction::Press,
        physical_key: EngineKey::Unidentified,
        modifiers: 0,
        consumed_modifiers: 0,
        unshifted_codepoint: None,
        text,
        composing: false,
    })
}

pub fn keyboard(
    session: &mut Session,
    event: KeyEvent,
    modifiers: ModifiersState,
) -> terminal_engine::Result<()> {
    let physical_key = match event.physical_key {
        PhysicalKey::Code(code) => physical(code),
        _ => EngineKey::Unidentified,
    };
    let text = event
        .text
        .as_deref()
        .unwrap_or("")
        .chars()
        .filter(|character| !character.is_control())
        .collect();
    let unshifted_codepoint = match &event.logical_key {
        Key::Character(text) => text
            .chars()
            .next()
            .map(|character| character.to_ascii_lowercase()),
        _ => None,
    };
    session.keyboard(KeyInput {
        action: match event.state {
            ElementState::Released => KeyAction::Release,
            ElementState::Pressed if event.repeat => KeyAction::Repeat,
            ElementState::Pressed => KeyAction::Press,
        },
        physical_key,
        modifiers: u32::from(modifiers.shift_key())
            | (u32::from(modifiers.control_key()) << 1)
            | (u32::from(modifiers.alt_key()) << 2)
            | (u32::from(modifiers.super_key()) << 3),
        consumed_modifiers: if modifiers.shift_key() { 1 } else { 0 },
        unshifted_codepoint,
        text,
        composing: false,
    })
}

fn physical(code: KeyCode) -> EngineKey {
    macro_rules! keys { ($($from:ident => $to:ident),* $(,)?) => { match code {
        $(KeyCode::$from => EngineKey::$to,)*
        _ => EngineKey::Unidentified,
    } }; }
    keys! {
        KeyA => A, KeyB => B, KeyC => C, KeyD => D, KeyE => E, KeyF => F,
        KeyG => G, KeyH => H, KeyI => I, KeyJ => J, KeyK => K, KeyL => L,
        KeyM => M, KeyN => N, KeyO => O, KeyP => P, KeyQ => Q, KeyR => R,
        KeyS => S, KeyT => T, KeyU => U, KeyV => V, KeyW => W, KeyX => X, KeyY => Y, KeyZ => Z,
        Digit0 => Digit0, Digit1 => Digit1, Digit2 => Digit2, Digit3 => Digit3,
        Digit4 => Digit4, Digit5 => Digit5, Digit6 => Digit6, Digit7 => Digit7, Digit8 => Digit8, Digit9 => Digit9,
        Backquote => Backquote, Backslash => Backslash, BracketLeft => BracketLeft, BracketRight => BracketRight,
        Comma => Comma, Equal => Equal, Minus => Minus, Period => Period, Quote => Quote, Semicolon => Semicolon, Slash => Slash,
        Enter => Enter, Tab => Tab, Space => Space, Backspace => Backspace, Escape => Escape,
        Delete => Delete, Insert => Insert, Home => Home, End => End, PageUp => PageUp, PageDown => PageDown,
        ArrowUp => ArrowUp, ArrowDown => ArrowDown, ArrowLeft => ArrowLeft, ArrowRight => ArrowRight,
        ShiftLeft => ShiftLeft, ShiftRight => ShiftRight, ControlLeft => ControlLeft, ControlRight => ControlRight,
        AltLeft => AltLeft, AltRight => AltRight, SuperLeft => MetaLeft, SuperRight => MetaRight,
        F1 => F1, F2 => F2, F3 => F3, F4 => F4, F5 => F5, F6 => F6,
        F7 => F7, F8 => F8, F9 => F9, F10 => F10, F11 => F11, F12 => F12,
        Numpad0 => Numpad0, Numpad1 => Numpad1, Numpad2 => Numpad2, Numpad3 => Numpad3,
        Numpad4 => Numpad4, Numpad5 => Numpad5, Numpad6 => Numpad6, Numpad7 => Numpad7,
        Numpad8 => Numpad8, Numpad9 => Numpad9, NumpadEnter => NumpadEnter,
        NumpadAdd => NumpadAdd, NumpadSubtract => NumpadSubtract, NumpadMultiply => NumpadMultiply,
        NumpadDivide => NumpadDivide, NumpadDecimal => NumpadDecimal,
    }
}
