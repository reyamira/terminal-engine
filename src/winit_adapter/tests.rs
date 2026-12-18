use super::*;
use crate::PhysicalKey;
use winit::{
    dpi::PhysicalPosition,
    event::{DeviceId, MouseButton as WinitButton, TouchPhase},
    keyboard::{Key, ModifiersState, NativeKeyCode},
};

fn geometry() -> WinitGeometry {
    WinitGeometry {
        origin: (20, 40),
        cell: (10, 20),
        grid: (80, 24),
    }
}

fn button(state: ElementState) -> WindowEvent {
    WindowEvent::MouseInput {
        device_id: DeviceId::dummy(),
        state,
        button: WinitButton::Left,
    }
}

fn key(action: KeyAction, composing: bool) -> KeyInput {
    KeyInput {
        action,
        physical_key: PhysicalKey::A,
        modifiers: 0,
        consumed_modifiers: 0,
        unshifted_codepoint: Some('a'),
        text: String::new(),
        composing,
    }
}

#[test]
fn physical_locations_preserve_keypad_sides_and_international_keys() {
    for (from, to) in [
        (KeyCode::KeyQ, PhysicalKey::Q),
        (KeyCode::SuperRight, PhysicalKey::MetaRight),
        (KeyCode::ControlLeft, PhysicalKey::ControlLeft),
        (KeyCode::NumpadEnter, PhysicalKey::NumpadEnter),
        (KeyCode::NumpadParenRight, PhysicalKey::NumpadParenRight),
        (KeyCode::IntlYen, PhysicalKey::IntlYen),
        (KeyCode::F25, PhysicalKey::F25),
        (KeyCode::Copy, PhysicalKey::Copy),
    ] {
        assert_eq!(physical_key(WinitPhysicalKey::Code(from)), to);
    }
    assert_eq!(
        physical_key(WinitPhysicalKey::Code(KeyCode::F35)),
        PhysicalKey::Unidentified
    );
    assert_eq!(
        physical_key(WinitPhysicalKey::Unidentified(NativeKeyCode::Xkb(999))),
        PhysicalKey::Unidentified
    );
}

#[test]
fn physical_text_removes_control_and_named_macos_placeholders_not_unicode() {
    assert_eq!(
        keyboard::physical_text("\r\t\u{7f}é界\u{e000}", false),
        "é界\u{e000}"
    );
    assert_eq!(keyboard::physical_text("\u{f701}", true), "");
    // A genuine character with this value is not a named function-key placeholder.
    assert_eq!(keyboard::physical_text("\u{f701}", false), "\u{f701}");
    let base = Key::Character("e".into());
    assert_eq!(keyboard::consumed_modifiers(6, "€", Some(&base)), 6);
    assert_eq!(keyboard::consumed_modifiers(6, "e", Some(&base)), 0);
    assert_eq!(keyboard::consumed_modifiers(7, "", Some(&base)), 0);
    assert_eq!(keyboard::consumed_modifiers(1, "E", Some(&base)), 1);
    assert_eq!(keyboard::consumed_modifiers(6, "€", None), 0);
}

#[test]
fn held_release_survives_composition_but_unmatched_release_is_dropped() {
    let mut adapter = WinitAdapter::default();
    let physical = WinitPhysicalKey::Code(KeyCode::KeyA);
    assert!(
        adapter
            .track_key(physical, key(KeyAction::Release, false))
            .is_none()
    );
    assert!(
        adapter
            .track_key(physical, key(KeyAction::Press, true))
            .is_none()
    );
    assert!(
        adapter
            .track_key(physical, key(KeyAction::Release, false))
            .is_none()
    );
    adapter
        .track_key(physical, key(KeyAction::Press, false))
        .unwrap();
    let release = adapter
        .track_key(physical, key(KeyAction::Release, true))
        .unwrap();
    assert!(matches!(release.action, KeyAction::Release));
    assert!(!release.composing);
    assert!(
        adapter
            .track_key(physical, key(KeyAction::Release, false))
            .is_none()
    );
}

#[test]
fn shortcut_repeat_does_not_strand_an_earlier_forwarded_press() {
    let mut adapter = WinitAdapter::default();
    let physical = WinitPhysicalKey::Code(KeyCode::KeyA);
    adapter.suppress_key(KeyCode::KeyA);
    assert!(adapter.suppresses_key(physical, ElementState::Pressed));
    assert!(adapter.suppresses_key(physical, ElementState::Released));
    assert!(!adapter.suppresses_key(physical, ElementState::Pressed));
    adapter
        .track_key(physical, key(KeyAction::Press, false))
        .unwrap();
    adapter.suppress_key(KeyCode::KeyA);
    assert!(adapter.suppresses_key(physical, ElementState::Pressed));
    assert!(!adapter.suppresses_key(physical, ElementState::Released));
    assert!(
        adapter
            .track_key(physical, key(KeyAction::Release, false))
            .is_some()
    );
}

#[test]
fn captured_pointer_keeps_signed_cells_and_outside_initial_press_is_dropped() {
    let mut adapter = WinitAdapter::default();
    adapter.set_cursor((19.0, 35.0));
    assert!(
        adapter
            .normalize(&button(ElementState::Pressed), geometry())
            .next()
            .is_none()
    );
    adapter.set_cursor((25.0, 50.0));
    let press = adapter
        .normalize(&button(ElementState::Pressed), geometry())
        .collect::<Vec<_>>();
    assert!(matches!(&press[..], [InteractionEvent::Pointer(event)]
        if event.column == 0 && event.row == 0
        && event.column_fraction == 0.5 && event.row_fraction == 0.5
        && !event.force_selection));
    let motion = WindowEvent::CursorMoved {
        device_id: DeviceId::dummy(),
        position: PhysicalPosition::new(19.0, 35.0),
    };
    let moved = adapter.normalize(&motion, geometry()).collect::<Vec<_>>();
    assert!(matches!(&moved[..], [InteractionEvent::Pointer(event)]
        if event.column == -1 && event.row == -1
        && (event.column_fraction - 0.9).abs() < 1e-12
        && event.row_fraction == 0.75));
    let released = adapter
        .normalize(&button(ElementState::Released), geometry())
        .collect::<Vec<_>>();
    assert!(matches!(&released[..], [InteractionEvent::Pointer(event)]
        if matches!(event.action, PointerAction::Release(MouseButton::Left))));
    assert!(adapter.normalize(&motion, geometry()).next().is_none());
}

#[test]
fn captured_release_with_unusable_coordinates_cancels_all_capture() {
    for (cell, grid, cursor) in [
        ((0, 20), (80, 24), (25.0, 50.0)),
        ((10, 0), (80, 24), (25.0, 50.0)),
        ((10, 20), (0, 24), (25.0, 50.0)),
        ((10, 20), (80, 0), (25.0, 50.0)),
        ((10, 20), (80, 24), (f64::NAN, 50.0)),
    ] {
        let mut adapter = WinitAdapter::default();
        adapter.set_cursor((25.0, 50.0));
        assert!(matches!(
            adapter
                .normalize(&button(ElementState::Pressed), geometry())
                .next(),
            Some(InteractionEvent::Pointer(_))
        ));
        let mut other_button = button(ElementState::Pressed);
        if let WindowEvent::MouseInput { button, .. } = &mut other_button {
            *button = WinitButton::Right;
        }
        assert!(matches!(
            adapter.normalize(&other_button, geometry()).next(),
            Some(InteractionEvent::Pointer(_))
        ));
        adapter.set_cursor(cursor);
        let cancelled = adapter
            .normalize(
                &button(ElementState::Released),
                WinitGeometry {
                    cell,
                    grid,
                    ..geometry()
                },
            )
            .collect::<Vec<_>>();
        assert!(matches!(&cancelled[..], [InteractionEvent::Cancel]));

        // Restoring geometry must not revive either captured button.
        adapter.set_cursor((25.0, 50.0));
        if let WindowEvent::MouseInput { state, .. } = &mut other_button {
            *state = ElementState::Released;
        }
        assert!(
            adapter
                .normalize(&other_button, geometry())
                .next()
                .is_none()
        );
        assert!(
            adapter
                .normalize(&button(ElementState::Released), geometry())
                .next()
                .is_none()
        );
        let motion = WindowEvent::CursorMoved {
            device_id: DeviceId::dummy(),
            position: PhysicalPosition::new(19.0, 35.0),
        };
        assert!(adapter.normalize(&motion, geometry()).next().is_none());
    }
}

#[test]
fn fractional_wheel_converts_physical_pixels_and_bounds_both_axes() {
    let mut adapter = WinitAdapter::default();
    adapter.set_cursor((25.0, 50.0));
    let wheel = |delta| WindowEvent::MouseWheel {
        device_id: DeviceId::dummy(),
        delta,
        phase: TouchPhase::Moved,
    };
    let events = adapter
        .normalize(
            &wheel(MouseScrollDelta::PixelDelta(PhysicalPosition::new(
                2.5, -5.0,
            ))),
            geometry(),
        )
        .collect::<Vec<_>>();
    assert!(matches!(&events[..], [InteractionEvent::ScrollAxes(event)]
        if event.horizontal == -0.25 && event.vertical == 0.25 && !event.force_local));
    let events = adapter
        .normalize(
            &wheel(MouseScrollDelta::LineDelta(10_000.0, -10_000.0)),
            geometry(),
        )
        .collect::<Vec<_>>();
    assert!(matches!(&events[..], [InteractionEvent::ScrollAxes(event)]
        if event.horizontal == -256.0 && event.vertical == 256.0));
    adapter.set_cursor((820.0, 50.0));
    assert!(
        adapter
            .normalize(&wheel(MouseScrollDelta::LineDelta(1.0, 1.0)), geometry())
            .next()
            .is_none()
    );
}

#[test]
fn ime_keeps_committed_private_use_text_and_clears_on_commit_or_focus_loss() {
    let mut adapter = WinitAdapter::default();
    let _ = adapter.normalize(
        &WindowEvent::Ime(Ime::Preedit("界".into(), Some((0, 3)))),
        geometry(),
    );
    assert_eq!(adapter.preedit(), "界");
    assert_eq!(adapter.preedit_cursor(), Some((0, 3)));
    let commit = adapter
        .normalize(
            &WindowEvent::Ime(Ime::Commit("\u{f701}".into())),
            geometry(),
        )
        .collect::<Vec<_>>();
    assert!(
        matches!(&commit[..], [InteractionEvent::Preedit(empty), InteractionEvent::CommitText(text)]
        if empty.is_empty() && text == "\u{f701}")
    );
    assert!(adapter.preedit().is_empty());
    let _ = adapter.normalize(
        &WindowEvent::Ime(Ime::Preedit("next".into(), None)),
        geometry(),
    );
    let _ = adapter.normalize(
        &WindowEvent::ModifiersChanged(ModifiersState::SHIFT.into()),
        geometry(),
    );
    adapter.set_cursor((25.0, 50.0));
    let _ = adapter.normalize(&button(ElementState::Pressed), geometry());
    let lost = adapter
        .normalize(&WindowEvent::Focused(false), geometry())
        .collect::<Vec<_>>();
    assert!(matches!(&lost[..], [InteractionEvent::Focus(false)]));
    assert!(adapter.preedit().is_empty());
    assert_eq!(adapter.modifiers(), 0);
    assert!(
        adapter
            .normalize(&button(ElementState::Released), geometry())
            .next()
            .is_none()
    );
}

#[test]
fn unusable_geometry_and_nonfinite_device_values_produce_no_terminal_input() {
    let mut adapter = WinitAdapter::default();
    adapter.set_cursor((25.0, 50.0));
    let invalid = WinitGeometry {
        cell: (0, 20),
        ..geometry()
    };
    assert!(
        adapter
            .normalize(&button(ElementState::Pressed), invalid)
            .next()
            .is_none()
    );
    assert!(geometry().cell_position((f64::NAN, 0.0)).is_none());
    assert!(
        geometry()
            .wheel(MouseScrollDelta::LineDelta(f32::INFINITY, 0.0))
            .is_none()
    );
    assert!(!geometry().contains((820.0, 50.0)));
}

#[test]
fn event_loop_wait_preserves_deadlines_without_idle_polling() {
    let deadline = Instant::now();
    assert_eq!(control_flow(None), ControlFlow::Wait);
    assert_eq!(
        control_flow(Some(deadline)),
        ControlFlow::WaitUntil(deadline)
    );
}
