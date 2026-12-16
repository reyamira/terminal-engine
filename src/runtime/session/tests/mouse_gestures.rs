use super::super::*;
use crate::{GestureInput, MouseInput};

fn encoded_mouse<'a>(
    session: &'a mut Session,
    action: &str,
    button: &str,
    column: u32,
    fraction: f64,
) -> &'a [u8] {
    let buttons = session
        .prepare_mouse(
            MouseInput {
                action: action.into(),
                button: button.into(),
                column,
                row: 0,
                column_fraction: fraction,
                row_fraction: 0.5,
                modifiers: 0,
            },
            session.mouse_buttons,
        )
        .unwrap();
    session.encode_mouse().unwrap();
    session.mouse_buttons = buttons;
    &session.encoded
}

#[test]
fn mouse_motion_follows_native_cell_and_pixel_protocols() {
    let mut session = Session::replay(SessionOptions {
        columns: 20,
        rows: 3,
        cell_width: 10,
        cell_height: 20,
        ..SessionOptions::default()
    })
    .unwrap();
    session.feed(b"\x1b[?1003h\x1b[?1006h").unwrap();
    #[cfg(feature = "native-offscreen")]
    assert!(libghostty_vt::offscreen::mouse_motion_tracking(&session.terminal).unwrap());
    assert_eq!(
        encoded_mouse(&mut session, "move", "none", 0, 0.1),
        b"\x1b[<35;1;1M"
    );
    assert!(encoded_mouse(&mut session, "move", "none", 0, 0.2).is_empty());
    assert_eq!(
        encoded_mouse(&mut session, "move", "none", 1, 0.1),
        b"\x1b[<35;2;1M"
    );
    assert_eq!(
        encoded_mouse(&mut session, "press", "left", 1, 0.1),
        b"\x1b[<0;2;1M"
    );
    assert!(encoded_mouse(&mut session, "move", "left", 1, 0.2).is_empty());
    assert_eq!(
        encoded_mouse(&mut session, "move", "left", 2, 0.1),
        b"\x1b[<32;3;1M"
    );
    assert_eq!(
        encoded_mouse(&mut session, "release", "left", 2, 0.1),
        b"\x1b[<0;3;1m"
    );
    session.feed(b"\x1b[?1016h").unwrap();
    assert_eq!(
        encoded_mouse(&mut session, "move", "none", 0, 0.1),
        b"\x1b[<35;1;10M"
    );
    assert_eq!(
        encoded_mouse(&mut session, "move", "none", 0, 0.2),
        b"\x1b[<35;2;10M"
    );
    // Mode bits can retain ANY_MOUSE when a later button-mode request takes effect.
    session.feed(b"\x1b[?1003h\x1b[?1002h\x1b[?1006h").unwrap();
    #[cfg(feature = "native-offscreen")]
    assert!(!libghostty_vt::offscreen::mouse_motion_tracking(&session.terminal).unwrap());
    assert!(encoded_mouse(&mut session, "move", "none", 0, 0.1).is_empty());
    assert_eq!(
        encoded_mouse(&mut session, "press", "left", 0, 0.1),
        b"\x1b[<0;1;1M"
    );
    assert_eq!(
        encoded_mouse(&mut session, "move", "left", 1, 0.1),
        b"\x1b[<32;2;1M"
    );
    assert_eq!(
        encoded_mouse(&mut session, "release", "left", 1, 0.1),
        b"\x1b[<0;2;1m"
    );
    session.feed(b"\x1b[?1003h").unwrap();
    #[cfg(feature = "native-offscreen")]
    assert!(libghostty_vt::offscreen::mouse_motion_tracking(&session.terminal).unwrap());
    assert_eq!(
        encoded_mouse(&mut session, "move", "none", 0, 0.1),
        b"\x1b[<35;1;1M"
    );
}

fn selection_gesture(action: &str, column: i32, clicks: u8) -> GestureInput {
    GestureInput {
        action: action.into(),
        column,
        row: 0,
        column_fraction: 0.5,
        row_fraction: 0.5,
        click_count: clicks,
        modifiers: 0,
    }
}

#[test]
fn configured_gestures_use_native_word_boundaries_and_click_behaviors() {
    use crate::SelectionBehavior;
    let mut session = Session::replay(SessionOptions {
        columns: 30,
        rows: 3,
        ..SessionOptions::default()
    })
    .unwrap();
    session.feed(b"alpha#beta tail").unwrap();
    session
        .set_gesture_options(GestureOptions {
            multi_click_interval_ms: 800,
            multi_click_distance_px: Some(0.0),
            word_boundary_codepoints: Some(vec!['#', ' ']),
            single_click: SelectionBehavior::Word,
            double_click: SelectionBehavior::Line,
            triple_click: SelectionBehavior::Word,
        })
        .unwrap();
    assert_eq!(
        session.gesture(selection_gesture("press", 7, 1)).unwrap(),
        "beta"
    );
    assert_eq!(
        session.gesture(selection_gesture("drag", 13, 1)).unwrap(),
        "beta tail"
    );
    session
        .gesture(selection_gesture("release", 13, 1))
        .unwrap();
    // A different cell is outside the configured zero-distance click sequence.
    assert_eq!(
        session.gesture(selection_gesture("press", 2, 1)).unwrap(),
        "alpha"
    );
    session.gesture(selection_gesture("release", 2, 1)).unwrap();
    assert_eq!(
        session.gesture(selection_gesture("press", 7, 2)).unwrap(),
        "alpha#beta tail"
    );
    session.gesture(selection_gesture("release", 7, 2)).unwrap();
    assert_eq!(
        session.gesture(selection_gesture("press", 7, 3)).unwrap(),
        "beta"
    );
    session.gesture(selection_gesture("release", 7, 3)).unwrap();
    session
        .set_gesture_options(GestureOptions::default())
        .unwrap();
    assert_eq!(session.selection_text().unwrap(), "beta");
    assert!(
        session
            .gesture(selection_gesture("press", 7, 1))
            .unwrap()
            .is_empty()
    );
    let previous = session.gesture_options().clone();
    for options in [
        GestureOptions {
            multi_click_distance_px: Some(f64::NAN),
            ..GestureOptions::default()
        },
        GestureOptions {
            multi_click_distance_px: Some(-1.0),
            ..GestureOptions::default()
        },
        GestureOptions {
            multi_click_interval_ms: u64::MAX,
            ..GestureOptions::default()
        },
    ] {
        assert!(session.set_gesture_options(options).is_err());
        assert_eq!(session.gesture_options(), &previous);
    }
}
