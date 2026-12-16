use super::*;
use crate::SessionOptions;

#[test]
fn inspection_preserves_independent_mouse_modes_and_negotiated_options() {
    let mut session = Session::replay(SessionOptions::default()).unwrap();
    session
        .feed(b"\x1b[?1;66;67;1035;1036;1039;9;1000;1002;1003;1005;1006;1015;1016;1004;2004;1007h")
        .unwrap();
    let modes = session.input_modes().unwrap();
    assert!(modes.cursor_keys && modes.keypad_keys && modes.backarrow_key);
    assert!(modes.numlock_keypad && modes.alt_esc_prefix && modes.alt_sends_esc);
    assert!(modes.x10_mouse && modes.normal_mouse && modes.button_mouse && modes.any_mouse);
    assert!(modes.mouse_tracking);
    assert!(modes.utf8_mouse && modes.sgr_mouse && modes.urxvt_mouse && modes.sgr_pixels_mouse);
    assert!(modes.focus_events && modes.bracketed_paste && modes.alternate_scroll);
    assert!(!modes.alternate_screen);
    // Inspecting replay state must not pretend that the session has a live input target.
    assert!(!session.mouse_tracking().unwrap());
    assert!(!session.alternate_scroll().unwrap());
    session.feed(b"\x1b[?1003h\x1b[?1002h").unwrap();
    let modes = session.input_modes().unwrap();
    assert!(modes.any_mouse && modes.button_mouse);
    session
        .feed(b"\x1b[?1;66;67;1035;1036;1039;9;1000;1002;1003;1005;1006;1015;1016;1004;2004;1007l")
        .unwrap();
    let modes = session.input_modes().unwrap();
    assert!(!modes.cursor_keys && !modes.keypad_keys && !modes.backarrow_key);
    assert!(!modes.numlock_keypad && !modes.alt_esc_prefix && !modes.alt_sends_esc);
    assert!(!modes.x10_mouse && !modes.normal_mouse && !modes.button_mouse && !modes.any_mouse);
    assert!(!modes.mouse_tracking);
    assert!(!modes.utf8_mouse && !modes.sgr_mouse && !modes.urxvt_mouse && !modes.sgr_pixels_mouse);
    assert!(!modes.focus_events && !modes.bracketed_paste && !modes.alternate_scroll);
}

#[test]
fn kitty_flags_follow_native_screen_stacks() {
    let mut session = Session::replay(SessionOptions::default()).unwrap();
    session.feed(b"\x1b[>31u\x1b[>1u\x1b[=2;2u").unwrap();
    let flags = session.input_modes().unwrap().kitty_keyboard;
    assert_eq!(flags.bits(), 3);
    assert!(flags.contains(KittyKeyboardFlags::DISAMBIGUATE));
    assert!(flags.contains(KittyKeyboardFlags::REPORT_EVENTS));
    assert!(!flags.contains(KittyKeyboardFlags::REPORT_ALL));
    session.feed(b"\x1b[<u\x1b[?1049h").unwrap();
    let modes = session.input_modes().unwrap();
    assert!(modes.alternate_screen);
    assert_eq!(modes.kitty_keyboard, KittyKeyboardFlags::DISABLED);
    session.feed(b"\x1b[>7u\x1b[?1049l").unwrap();
    let modes = session.input_modes().unwrap();
    assert!(!modes.alternate_screen);
    assert_eq!(modes.kitty_keyboard, KittyKeyboardFlags::ALL);
    session.feed(b"\x1b[<99u").unwrap();
    assert_eq!(
        session.input_modes().unwrap().kitty_keyboard,
        KittyKeyboardFlags::DISABLED
    );
}

#[test]
fn cursor_metadata_comes_from_the_active_terminal_area() {
    let mut session = Session::replay(SessionOptions {
        columns: 4,
        rows: 2,
        ..SessionOptions::default()
    })
    .unwrap();
    session.feed(b"abcd\x1b[?25l\x1b[?12h").unwrap();
    let cursor = session.input_cursor().unwrap();
    assert_eq!((cursor.column, cursor.row), (3, 0));
    assert!(!cursor.visible);
    assert!(cursor.blinking && cursor.pending_wrap);
    assert!(!cursor.at_prompt);
    session.feed(b"\r\n\x1b[?25h\x1b[?12l").unwrap();
    let cursor = session.input_modes().unwrap().cursor;
    assert_eq!((cursor.column, cursor.row), (0, 1));
    assert!(cursor.visible);
    assert!(!cursor.blinking && !cursor.pending_wrap);
}

#[test]
fn kitty_flag_serialization_retains_unknown_bits() {
    let flags = KittyKeyboardFlags::from_bits_retain(0x81);
    let json = serde_json::to_string(&flags).unwrap();
    let restored: KittyKeyboardFlags = serde_json::from_str(&json).unwrap();
    assert_eq!(restored.bits(), 0x81);
    assert!(restored.contains(KittyKeyboardFlags::DISAMBIGUATE));
}
