use crate::model::{KeyAction, KeyInput};
use libghostty_vt::key::{Key, Mods};

pub fn modifiers(bits: u32) -> Mods {
    let mut result = Mods::empty();
    if bits & 1 != 0 {
        result |= Mods::SHIFT;
    }
    if bits & 2 != 0 {
        result |= Mods::CTRL;
    }
    if bits & 4 != 0 {
        result |= Mods::ALT;
    }
    if bits & 8 != 0 {
        result |= Mods::SUPER;
    }
    if bits & 16 != 0 {
        result |= Mods::CAPS_LOCK;
    }
    if bits & 32 != 0 {
        result |= Mods::NUM_LOCK;
    }
    if bits & 64 != 0 {
        result |= Mods::SHIFT_SIDE;
    }
    if bits & 128 != 0 {
        result |= Mods::CTRL_SIDE;
    }
    if bits & 256 != 0 {
        result |= Mods::ALT_SIDE;
    }
    if bits & 512 != 0 {
        result |= Mods::SUPER_SIDE;
    }
    result
}

fn character_key(character: char) -> Key {
    match character.to_ascii_lowercase() {
        'a' => Key::A,
        'b' => Key::B,
        'c' => Key::C,
        'd' => Key::D,
        'e' => Key::E,
        'f' => Key::F,
        'g' => Key::G,
        'h' => Key::H,
        'i' => Key::I,
        'j' => Key::J,
        'k' => Key::K,
        'l' => Key::L,
        'm' => Key::M,
        'n' => Key::N,
        'o' => Key::O,
        'p' => Key::P,
        'q' => Key::Q,
        'r' => Key::R,
        's' => Key::S,
        't' => Key::T,
        'u' => Key::U,
        'v' => Key::V,
        'w' => Key::W,
        'x' => Key::X,
        'y' => Key::Y,
        'z' => Key::Z,
        '0' | ')' => Key::Digit0,
        '1' | '!' => Key::Digit1,
        '2' | '@' => Key::Digit2,
        '3' | '#' => Key::Digit3,
        '4' | '$' => Key::Digit4,
        '5' | '%' => Key::Digit5,
        '6' | '^' => Key::Digit6,
        '7' | '&' => Key::Digit7,
        '8' | '*' => Key::Digit8,
        '9' | '(' => Key::Digit9,
        ' ' => Key::Space,
        '[' | '{' => Key::BracketLeft,
        ']' | '}' => Key::BracketRight,
        '\\' | '|' => Key::Backslash,
        ';' | ':' => Key::Semicolon,
        '\'' | '"' => Key::Quote,
        ',' | '<' => Key::Comma,
        '.' | '>' => Key::Period,
        '/' | '?' => Key::Slash,
        '-' | '_' => Key::Minus,
        '=' | '+' => Key::Equal,
        '`' | '~' => Key::Backquote,
        _ => Key::Unidentified,
    }
}

pub fn agent_key(name: &str) -> crate::Result<KeyInput> {
    let mut modifiers = 0;
    let mut pieces = name.split('+').peekable();
    let mut key = "";
    while let Some(piece) = pieces.next() {
        if pieces.peek().is_none() {
            key = piece;
            break;
        }
        modifiers |= match piece.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => 2,
            "alt" => 4,
            "shift" => 1,
            "super" | "meta" => 8,
            _ => return Err(crate::Error::invalid("unknown key modifier")),
        };
    }
    let lower = key.to_ascii_lowercase();
    let physical_key = match lower.as_str() {
        "enter" | "return" => Key::Enter,
        "backspace" => Key::Backspace,
        "tab" => Key::Tab,
        "escape" | "esc" => Key::Escape,
        "up" => Key::ArrowUp,
        "down" => Key::ArrowDown,
        "left" => Key::ArrowLeft,
        "right" => Key::ArrowRight,
        "home" => Key::Home,
        "end" => Key::End,
        "delete" => Key::Delete,
        "insert" => Key::Insert,
        "pageup" | "page_up" => Key::PageUp,
        "pagedown" | "page_down" => Key::PageDown,
        "f1" => Key::F1,
        "f2" => Key::F2,
        "f3" => Key::F3,
        "f4" => Key::F4,
        "f5" => Key::F5,
        "f6" => Key::F6,
        "f7" => Key::F7,
        "f8" => Key::F8,
        "f9" => Key::F9,
        "f10" => Key::F10,
        "f11" => Key::F11,
        "f12" => Key::F12,
        "space" => Key::Space,
        _ if key.chars().count() == 1 => character_key(key.chars().next().unwrap()),
        _ => return Err(crate::Error::invalid("unknown key name")),
    };
    let text = if lower == "space" {
        " "
    } else if key.chars().count() == 1 {
        key
    } else {
        ""
    };
    Ok(KeyInput {
        action: KeyAction::Press,
        physical_key,
        modifiers,
        consumed_modifiers: if modifiers & 1 != 0 && !text.is_empty() {
            1
        } else {
            0
        },
        unshifted_codepoint: text
            .chars()
            .next()
            .map(|character| character.to_ascii_lowercase()),
        text: text.into(),
        composing: false,
    })
}
