use serde::Deserialize;
use terminal_engine::{KeyAction, KeyInput, MouseInput, PhysicalKey, Session};

#[path = "../../../src/browser_key.rs"]
mod browser_key;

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

pub fn encode(
    session: &mut Session,
    input: BrowserInput,
    max_bytes: usize,
) -> terminal_engine::Result<()> {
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
            session.keyboard(KeyInput {
                action,
                physical_key: physical_key(&code, &key),
                modifiers,
                consumed_modifiers,
                unshifted_codepoint: browser_key::unshifted_codepoint(&key, modifiers),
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

fn physical_key(code: &str, key: &str) -> PhysicalKey {
    PhysicalKey::try_from(browser_key::physical_key(code, key)).unwrap_or(PhysicalKey::Unidentified)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The browser table has no names from the native enum, so an update could shift it.
    #[test]
    fn browser_key_numbers_match_the_native_keys() {
        for number in 0..=i32::from(PhysicalKey::Pause) {
            let native = PhysicalKey::try_from(number).unwrap();
            let mut name = format!("{native:?}");
            if name.len() == 1 {
                name.insert_str(0, "Key");
            }
            assert_eq!(physical_key(&name, ""), native, "{name}");
        }
    }
}
