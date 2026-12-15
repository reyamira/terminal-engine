use super::super::*;
use crate::{KeyAction, KeyInput, PhysicalKey, input};

fn keyboard_event(
    action: KeyAction,
    key: PhysicalKey,
    modifiers: u32,
    text: &str,
    unshifted: Option<char>,
) -> KeyInput {
    KeyInput {
        action,
        physical_key: key,
        modifiers,
        consumed_modifiers: 0,
        unshifted_codepoint: unshifted,
        text: text.into(),
        composing: false,
    }
}

#[test]
fn keyboard_preserves_layout_text_and_clears_reused_event_state() {
    let mut session = Session::replay(SessionOptions {
        columns: 20,
        rows: 3,
        ..SessionOptions::default()
    })
    .unwrap();
    session
        .encode_key(keyboard_event(
            KeyAction::Press,
            PhysicalKey::Y,
            2,
            "z",
            Some('z'),
        ))
        .unwrap();
    assert_eq!(session.encoded, b"\x1a");
    let mut shifted = keyboard_event(KeyAction::Press, PhysicalKey::Digit1, 1, "!", Some('1'));
    shifted.consumed_modifiers = 1;
    session.encode_key(shifted).unwrap();
    assert_eq!(session.encoded, b"!");
    let mut composing = keyboard_event(KeyAction::Press, PhysicalKey::A, 0, "", Some('a'));
    composing.composing = true;
    session.encode_key(composing).unwrap();
    assert!(session.encoded.is_empty());
    // Reused native events must not retain text, modifiers, or codepoints.
    session
        .encode_key(input::agent_key("ctrl+c").unwrap())
        .unwrap();
    assert_eq!(session.encoded, b"\x03");
    session
        .encode_key(input::agent_key("enter").unwrap())
        .unwrap();
    assert_eq!(session.encoded, b"\r");
    session
        .encode_key(keyboard_event(
            KeyAction::Press,
            PhysicalKey::ShiftLeft,
            1,
            "",
            None,
        ))
        .unwrap();
    assert!(session.encoded.is_empty());
}

#[test]
fn keyboard_tracks_negotiated_unicode_event_reporting() {
    let mut session = Session::replay(SessionOptions {
        columns: 20,
        rows: 3,
        ..SessionOptions::default()
    })
    .unwrap();
    session.feed(b"\x1b[>31u").unwrap();
    for (action, expected) in [
        (KeyAction::Press, b"\x1b[233;;233u".as_slice()),
        (KeyAction::Repeat, b"\x1b[233;1:2;233u".as_slice()),
        (KeyAction::Release, b"\x1b[233;1:3u".as_slice()),
    ] {
        session
            .encode_key(keyboard_event(
                action,
                PhysicalKey::Unidentified,
                0,
                "é",
                Some('é'),
            ))
            .unwrap();
        assert_eq!(session.encoded, expected);
    }
    session.feed(b"\x1b[<u").unwrap();
    session
        .encode_key(keyboard_event(
            KeyAction::Release,
            PhysicalKey::Unidentified,
            0,
            "é",
            Some('é'),
        ))
        .unwrap();
    assert!(session.encoded.is_empty());
}

#[test]
fn keyboard_rejects_invalid_identity_and_committed_text() {
    for invalid in [
        json!({"action":"press","physical_key":176}),
        json!({"action":"press","physical_key":-1}),
        json!({"action":"type","physical_key":20}),
        json!({"action":"press","physical_key":20,"unshifted_codepoint":"ab"}),
        json!({"action":"press","physical_key":20,"preedit":"a"}),
    ] {
        assert!(serde_json::from_value::<KeyInput>(invalid).is_err());
    }
    let mut session = Session::replay(SessionOptions {
        columns: 20,
        rows: 3,
        ..SessionOptions::default()
    })
    .unwrap();
    for text in ["\0", "\n", "\u{7f}", "valid\ninvalid"] {
        assert!(
            session
                .encode_key(keyboard_event(
                    KeyAction::Press,
                    PhysicalKey::Unidentified,
                    0,
                    text,
                    None
                ))
                .is_err()
        );
    }
    assert!(
        session
            .encode_key(keyboard_event(
                KeyAction::Press,
                PhysicalKey::A,
                1024,
                "a",
                Some('a')
            ))
            .is_err()
    );
}

#[test]
fn keyboard_preserves_committed_private_use_unicode() {
    let mut session = Session::replay(SessionOptions {
        columns: 20,
        rows: 3,
        ..SessionOptions::default()
    })
    .unwrap();
    for character in [
        '\u{e000}',
        '\u{f700}',
        '\u{f8ff}',
        '\u{f0000}',
        '\u{10fffd}',
    ] {
        let text = character.to_string();
        assert!(crate::is_valid_key_text(&text));
        session
            .encode_key(keyboard_event(
                KeyAction::Press,
                PhysicalKey::Unidentified,
                0,
                &text,
                Some(character),
            ))
            .unwrap();
        assert_eq!(session.encoded, text.as_bytes());
    }
    session.feed(b"\x1b[>31u").unwrap();
    session
        .encode_key(keyboard_event(
            KeyAction::Press,
            PhysicalKey::Unidentified,
            0,
            "\u{f700}",
            Some('\u{f700}'),
        ))
        .unwrap();
    assert_eq!(session.encoded, b"\x1b[63232;;63232u");
    // A text commit has no physical/base key, even under report-all.
    session
        .encode_key(keyboard_event(
            KeyAction::Press,
            PhysicalKey::Unidentified,
            0,
            "\u{f700}é",
            None,
        ))
        .unwrap();
    assert_eq!(session.encoded, "\u{f700}é".as_bytes());
}
