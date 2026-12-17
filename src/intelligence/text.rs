use super::{IntelligenceSource, TextSignal};

/// Maximum UTF-8 bytes retained for a display field.
pub const DISPLAY_BYTES: usize = 4096;

pub(super) fn set_text(
    slot: &mut Option<TextSignal>,
    source: IntelligenceSource,
    bytes: &[u8],
) -> bool {
    let text = display_text(bytes);
    let next = (!text.is_empty()).then_some(TextSignal { source, text });
    let changed = *slot != next;
    *slot = next;
    changed
}

/// Bound display-only text and remove controls and invisible formatting,
/// including bidi overrides/isolates. Never use display strings as identity keys.
pub fn display_text(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len().min(DISPLAY_BYTES));
    for chunk in bytes.utf8_chunks() {
        let replacement = (!chunk.invalid().is_empty()).then_some('\u{fffd}');
        for character in chunk.valid().chars().chain(replacement) {
            if !display_character(character) {
                continue;
            }
            if text.len() + character.len_utf8() > DISPLAY_BYTES {
                return text;
            }
            text.push(character);
        }
    }
    text
}

pub(super) fn is_display_text(value: &str) -> bool {
    value.len() <= DISPLAY_BYTES && value.chars().all(display_character)
}

fn display_character(character: char) -> bool {
    !character.is_control()
        && !matches!(character,
            '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}'..='\u{1160}' |
            '\u{17b4}'..='\u{17b5}' | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}' |
            '\u{2028}'..='\u{202f}' | '\u{2060}'..='\u{206f}' | '\u{3164}' |
            '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{ffa0}' | '\u{fff9}'..='\u{fffb}' |
            '\u{1bca0}'..='\u{1bca3}' | '\u{1d173}'..='\u{1d17a}' | '\u{e0000}'..='\u{e0fff}')
}
