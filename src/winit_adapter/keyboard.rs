use crate::{KeyAction, KeyInput, PhysicalKey};
use winit::{
    event::{ElementState, KeyEvent},
    keyboard::{Key, KeyCode, PhysicalKey as WinitPhysicalKey},
};

pub(super) fn key_input(event: &KeyEvent, modifiers: u32, composing: bool) -> KeyInput {
    let unmodified = key_without_modifiers(event);
    let unshifted_codepoint = match &unmodified {
        Some(Key::Character(text)) => text.chars().next(),
        _ => None,
    };
    let text = if event.state == ElementState::Released {
        String::new()
    } else {
        physical_text(
            event.text.as_deref().unwrap_or(""),
            cfg!(target_os = "macos") && matches!(&event.logical_key, Key::Named(_)),
        )
    };
    let consumed_modifiers = consumed_modifiers(modifiers, &text, unmodified.as_ref());
    KeyInput {
        action: if event.state == ElementState::Released {
            KeyAction::Release
        } else if event.repeat {
            KeyAction::Repeat
        } else {
            KeyAction::Press
        },
        physical_key: physical_key(event.physical_key),
        modifiers,
        consumed_modifiers,
        unshifted_codepoint,
        text,
        composing: composing || matches!(&event.logical_key, Key::Dead(_)),
    }
}

pub(super) fn physical_text(text: &str, macos_named_key: bool) -> String {
    text.chars()
        .filter(|character| {
            !matches!(*character, '\0'..='\u{1f}' | '\u{7f}')
                && !(macos_named_key && ('\u{f700}'..='\u{f8ff}').contains(character))
        })
        .collect()
}

pub(super) fn consumed_modifiers(modifiers: u32, text: &str, unmodified: Option<&Key>) -> u32 {
    if text.is_empty() {
        return 0;
    }
    let mut consumed = modifiers & 1;
    // Winit exposes layout text, not the platform consumed-modifier mask.
    // Preserve its Ctrl+Alt layout-text heuristic (AltGr on common layouts).
    if modifiers & 6 == 6
        && matches!(unmodified, Some(Key::Character(base)) if base.as_str() != text)
    {
        consumed |= 6;
    }
    consumed
}

// Winit exposes its supplement only on native desktop platforms. On other
// platforms, leave the unknown unshifted codepoint unset rather than inventing
// a US-layout value or treating modified logical text as unmodified text.
#[cfg(any(
    target_os = "windows",
    target_os = "macos",
    all(
        unix,
        not(any(target_os = "ios", target_os = "android", target_os = "emscripten"))
    )
))]
fn key_without_modifiers(event: &KeyEvent) -> Option<Key> {
    use winit::platform::modifier_supplement::KeyEventExtModifierSupplement;
    Some(event.key_without_modifiers())
}

#[cfg(not(any(
    target_os = "windows",
    target_os = "macos",
    all(
        unix,
        not(any(target_os = "ios", target_os = "android", target_os = "emscripten"))
    )
)))]
fn key_without_modifiers(_: &KeyEvent) -> Option<Key> {
    None
}

/// Map Winit's cross-platform physical location, not the logical layout label.
/// Winit already translates native scancodes. Unsupported locations remain
/// unidentified; their committed text can still pass through the key event.
/// This explicit map avoids assuming equal enum discriminants across crates.
pub fn physical_key(key: WinitPhysicalKey) -> PhysicalKey {
    let WinitPhysicalKey::Code(code) = key else {
        return PhysicalKey::Unidentified;
    };
    macro_rules! keys {
        ($($from:ident => $to:ident),* $(,)?) => {
            match code { $(KeyCode::$from => PhysicalKey::$to,)* _ => PhysicalKey::Unidentified }
        };
    }
    keys! {
        KeyA => A, KeyB => B, KeyC => C, KeyD => D, KeyE => E, KeyF => F, KeyG => G,
        KeyH => H, KeyI => I, KeyJ => J, KeyK => K, KeyL => L, KeyM => M, KeyN => N,
        KeyO => O, KeyP => P, KeyQ => Q, KeyR => R, KeyS => S, KeyT => T, KeyU => U,
        KeyV => V, KeyW => W, KeyX => X, KeyY => Y, KeyZ => Z,
        Backquote => Backquote, Backslash => Backslash, BracketLeft => BracketLeft,
        BracketRight => BracketRight, Comma => Comma, Digit0 => Digit0,
        Digit1 => Digit1, Digit2 => Digit2, Digit3 => Digit3, Digit4 => Digit4,
        Digit5 => Digit5, Digit6 => Digit6, Digit7 => Digit7, Digit8 => Digit8, Digit9 => Digit9,
        Equal => Equal, IntlBackslash => IntlBackslash, IntlRo => IntlRo, IntlYen => IntlYen,
        Minus => Minus, Period => Period, Quote => Quote, Semicolon => Semicolon, Slash => Slash,
        AltLeft => AltLeft, AltRight => AltRight, Backspace => Backspace, CapsLock => CapsLock,
        ContextMenu => ContextMenu, ControlLeft => ControlLeft, ControlRight => ControlRight,
        Enter => Enter, SuperLeft => MetaLeft, SuperRight => MetaRight, ShiftLeft => ShiftLeft,
        ShiftRight => ShiftRight, Space => Space, Tab => Tab, Convert => Convert, KanaMode => KanaMode,
        NonConvert => NonConvert, Delete => Delete, End => End, Help => Help, Home => Home,
        Insert => Insert, PageDown => PageDown, PageUp => PageUp, ArrowDown => ArrowDown,
        ArrowLeft => ArrowLeft, ArrowRight => ArrowRight, ArrowUp => ArrowUp, NumLock => NumLock,
        Numpad0 => Numpad0, Numpad1 => Numpad1, Numpad2 => Numpad2, Numpad3 => Numpad3,
        Numpad4 => Numpad4, Numpad5 => Numpad5, Numpad6 => Numpad6, Numpad7 => Numpad7,
        Numpad8 => Numpad8, Numpad9 => Numpad9, NumpadAdd => NumpadAdd, NumpadBackspace => NumpadBackspace,
        NumpadClear => NumpadClear, NumpadClearEntry => NumpadClearEntry, NumpadComma => NumpadComma,
        NumpadDecimal => NumpadDecimal, NumpadDivide => NumpadDivide, NumpadEnter => NumpadEnter,
        NumpadEqual => NumpadEqual, NumpadMemoryAdd => NumpadMemoryAdd, NumpadMemoryClear => NumpadMemoryClear,
        NumpadMemoryRecall => NumpadMemoryRecall, NumpadMemoryStore => NumpadMemoryStore,
        NumpadMemorySubtract => NumpadMemorySubtract, NumpadMultiply => NumpadMultiply,
        NumpadParenLeft => NumpadParenLeft, NumpadParenRight => NumpadParenRight,
        NumpadSubtract => NumpadSubtract,
        Escape => Escape, F1 => F1, F2 => F2, F3 => F3, F4 => F4, F5 => F5, F6 => F6,
        F7 => F7, F8 => F8, F9 => F9, F10 => F10, F11 => F11, F12 => F12, F13 => F13,
        F14 => F14, F15 => F15, F16 => F16, F17 => F17, F18 => F18, F19 => F19, F20 => F20,
        F21 => F21, F22 => F22, F23 => F23, F24 => F24, F25 => F25, Fn => Fn, FnLock => FnLock,
        PrintScreen => PrintScreen, ScrollLock => ScrollLock, Pause => Pause,
        BrowserBack => BrowserBack, BrowserFavorites => BrowserFavorites, BrowserForward => BrowserForward,
        BrowserHome => BrowserHome, BrowserRefresh => BrowserRefresh, BrowserSearch => BrowserSearch,
        BrowserStop => BrowserStop, Eject => Eject, LaunchApp1 => LaunchApp1, LaunchApp2 => LaunchApp2,
        LaunchMail => LaunchMail, MediaPlayPause => MediaPlayPause, MediaSelect => MediaSelect,
        MediaStop => MediaStop, MediaTrackNext => MediaTrackNext, MediaTrackPrevious => MediaTrackPrevious,
        Power => Power, Sleep => Sleep, AudioVolumeDown => AudioVolumeDown, AudioVolumeMute => AudioVolumeMute,
        AudioVolumeUp => AudioVolumeUp, WakeUp => WakeUp, Copy => Copy, Cut => Cut, Paste => Paste,
    }
}
