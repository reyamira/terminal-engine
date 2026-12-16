use std::time::Duration;
use terminal_engine::{KeyAction, KeyInput, PhysicalKey};

pub type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;
pub const TIMEOUT: Duration = Duration::from_secs(5);
pub const CHILD: &str = "set -eu; stty -echo; printf 'fixture-ready\\r\\n'; IFS= read -r first; printf 'keyboard:%s\\r\\n' \"$first\"; IFS= read -r second; printf 'raw:%s\\r\\n' \"$second\"; printf 'size:'; stty size; printf 'final-drain-marker\\r\\n'; exit 7";

pub fn enter() -> KeyInput {
    KeyInput {
        action: KeyAction::Press,
        physical_key: PhysicalKey::Enter,
        modifiers: 0,
        consumed_modifiers: 0,
        unshifted_codepoint: None,
        text: String::new(),
        composing: false,
    }
}
