//! Browser keyboard events as native key events. The browser host includes this
//! file too, so both paths give the native encoder the same key.

/// W3C `KeyboardEvent.code` names at their pinned Ghostty key number.
#[rustfmt::skip]
const KEYS: [&str; 151] = [
    "Unidentified", "Backquote", "Backslash", "BracketLeft", "BracketRight", "Comma", "Digit0",
    "Digit1", "Digit2", "Digit3", "Digit4", "Digit5", "Digit6", "Digit7", "Digit8", "Digit9",
    "Equal", "IntlBackslash", "IntlRo", "IntlYen", "KeyA", "KeyB", "KeyC", "KeyD", "KeyE",
    "KeyF", "KeyG", "KeyH", "KeyI", "KeyJ", "KeyK", "KeyL", "KeyM", "KeyN", "KeyO", "KeyP",
    "KeyQ", "KeyR", "KeyS", "KeyT", "KeyU", "KeyV", "KeyW", "KeyX", "KeyY", "KeyZ", "Minus",
    "Period", "Quote", "Semicolon", "Slash", "AltLeft", "AltRight", "Backspace", "CapsLock",
    "ContextMenu", "ControlLeft", "ControlRight", "Enter", "MetaLeft", "MetaRight",
    "ShiftLeft", "ShiftRight", "Space", "Tab", "Convert", "KanaMode", "NonConvert", "Delete",
    "End", "Help", "Home", "Insert", "PageDown", "PageUp", "ArrowDown", "ArrowLeft",
    "ArrowRight", "ArrowUp", "NumLock", "Numpad0", "Numpad1", "Numpad2", "Numpad3", "Numpad4",
    "Numpad5", "Numpad6", "Numpad7", "Numpad8", "Numpad9", "NumpadAdd", "NumpadBackspace",
    "NumpadClear", "NumpadClearEntry", "NumpadComma", "NumpadDecimal", "NumpadDivide",
    "NumpadEnter", "NumpadEqual", "NumpadMemoryAdd", "NumpadMemoryClear", "NumpadMemoryRecall",
    "NumpadMemoryStore", "NumpadMemorySubtract", "NumpadMultiply", "NumpadParenLeft",
    "NumpadParenRight", "NumpadSubtract", "NumpadSeparator", "NumpadUp", "NumpadDown",
    "NumpadRight", "NumpadLeft", "NumpadBegin", "NumpadHome", "NumpadEnd", "NumpadInsert",
    "NumpadDelete", "NumpadPageUp", "NumpadPageDown", "Escape", "F1", "F2", "F3", "F4", "F5",
    "F6", "F7", "F8", "F9", "F10", "F11", "F12", "F13", "F14", "F15", "F16", "F17", "F18",
    "F19", "F20", "F21", "F22", "F23", "F24", "F25", "Fn", "FnLock", "PrintScreen",
    "ScrollLock", "Pause",
];

fn number(matches: impl Fn(&str) -> bool) -> Option<i32> {
    KEYS.iter().position(|name| matches(name)).map(|i| i as i32)
}

/// The Ghostty key number of an event. A named `key` states the function, which a
/// remapped keyboard or Num Lock can separate from the position in `code`.
pub fn physical_key(code: &str, key: &str) -> i32 {
    let keypad = code.starts_with("Numpad").then(|| match key {
        "Clear" => "Begin",
        _ => key.strip_prefix("Arrow").unwrap_or(key),
    });
    keypad
        .and_then(|key| number(|name| name.strip_prefix("Numpad") == Some(key)))
        .or_else(|| number(|name| name == key))
        .or_else(|| number(|name| name == code))
        .unwrap_or(0)
}

/// The character without Shift, or `None` when the browser does not report it.
/// Only letters show it: a shifted symbol depends on the keyboard layout.
pub fn unshifted_codepoint(key: &str, modifiers: u32) -> Option<char> {
    let mut characters = key.chars();
    let character = characters.next().filter(|_| characters.next().is_none())?;
    let mut lowercase = character.to_lowercase();
    let unshifted = lowercase.next().filter(|_| lowercase.next().is_none())?;
    (unshifted != character || modifiers & 1 == 0).then_some(unshifted)
}
