use super::*;
use crate::model::{FrameOptions, SessionOptions};

fn session(columns: u32, rows: u32) -> Session {
    Session::replay(SessionOptions {
        columns,
        rows,
        cell_width: 1,
        cell_height: 1,
        ..SessionOptions::default()
    })
    .unwrap()
}

fn word(column: u32, row: u32) -> SelectionInput {
    SelectionInput {
        kind: "word".into(),
        column,
        row,
        end_column: None,
        end_row: None,
        rectangle: false,
    }
}

#[test]
fn observer_operations_preserve_the_owner() {
    let mut owner = session(12, 2);
    owner.feed(b"first\r\nsecond\r\nthird\r\nfourth").unwrap();
    owner.scroll(ScrollNavigation::Top).unwrap();
    let owner_selection = owner.select(word(0, 0)).unwrap();
    owner.search("first", None).unwrap();
    owner.set_preedit("draft").unwrap();
    let revision = owner.revision();
    let viewport = owner.viewport_offset;
    let owner_frame = serde_json::to_value(owner.frame().unwrap()).unwrap();
    let mut view = owner.view().unwrap();
    assert_eq!(view.viewport_offset().unwrap(), 0);
    assert_eq!(view.selection_text().unwrap(), "");
    view.scroll(ScrollNavigation::Top).unwrap();
    view.select(word(0, 0)).unwrap();
    assert!(view.search("fourth", None).unwrap().selected.is_some());
    view.frame().unwrap();
    view.clear_selection().unwrap();
    assert_eq!(owner.revision(), revision);
    assert_eq!(owner.viewport_offset, viewport);
    assert_eq!(owner.selection_text().unwrap(), owner_selection);
    assert_eq!(owner.search.needle().unwrap().unwrap(), b"first");
    assert_eq!(
        serde_json::to_value(owner.frame().unwrap()).unwrap(),
        owner_frame
    );
}

#[test]
fn frames_do_not_borrow_the_source_or_block_output() {
    let mut owner = session(12, 2);
    owner.feed(b"before").unwrap();
    let mut view = owner.view().unwrap();
    let mut other = owner.view().unwrap();
    assert_eq!(other.frame().unwrap().lines[0].cells[0].text, "b");
    let frame = view.frame().unwrap();
    owner.feed(b"\r\nafter").unwrap();
    assert_eq!(frame.lines[0].cells[0].text, "b");
    assert_eq!(other.frame().unwrap().lines[1].cells[0].text, "a");
    assert!(view.screen_text().unwrap().contains("after"));
    assert_eq!(view.frame().unwrap().lines[1].cells[0].text, "a");
    owner.feed(b"\rnext").unwrap();
    assert_eq!(view.frame().unwrap().lines[1].cells[0].text, "n");
    assert_eq!(other.frame().unwrap().lines[1].cells[0].text, "n");
}

#[test]
fn shared_captures_preserve_sparse_row_revisions() {
    let mut owner = session(12, 3);
    owner.feed(b"first\r\nsecond\r\nthird").unwrap();
    let mut first = owner.view().unwrap();
    let mut second = owner.view().unwrap();
    let initial_first: Vec<_> = first
        .frame()
        .unwrap()
        .lines
        .iter()
        .map(|row| row.revision)
        .collect();
    let initial_second: Vec<_> = second
        .frame()
        .unwrap()
        .lines
        .iter()
        .map(|row| row.revision)
        .collect();
    owner.feed(b"\x1b[2;1Hchanged").unwrap();
    for (view, initial) in [(&mut first, initial_first), (&mut second, initial_second)] {
        let frame = view.frame().unwrap();
        assert_eq!(frame.lines[0].revision, initial[0]);
        assert_ne!(frame.lines[1].revision, initial[1]);
        assert_eq!(frame.lines[1].cells[0].text, "c");
        assert_eq!(frame.lines[2].revision, initial[2]);
        let revisions: Vec<_> = frame.lines.iter().map(|row| row.revision).collect();
        assert_eq!(
            view.frame()
                .unwrap()
                .lines
                .iter()
                .map(|row| row.revision)
                .collect::<Vec<_>>(),
            revisions
        );
    }
    owner.feed(b"\x1b[1;1HA").unwrap();
    first.frame().unwrap();
    owner.feed(b"\x1b[3;1HB").unwrap();
    first.frame().unwrap();
    drop(first);
    let late = second.frame().unwrap();
    assert_eq!(late.lines[0].cells[0].text, "A");
    assert_eq!(late.lines[2].cells[0].text, "B");
}

#[test]
fn passive_operations_refresh_shared_frame_revisions_without_output() {
    let mut owner = session(12, 2);
    owner.feed(b"first\r\nsecond\r\nthird").unwrap();
    let mut first = owner.view().unwrap();
    let mut second = owner.view().unwrap();
    let rows: Vec<_> = first
        .frame()
        .unwrap()
        .lines
        .iter()
        .map(|row| row.revision)
        .collect();
    second.frame().unwrap();
    assert!(Rc::ptr_eq(
        first.shared_frame.as_ref().unwrap(),
        second.shared_frame.as_ref().unwrap()
    ));
    let owner_revision = owner.revision();
    for bottom in [false, true] {
        let previous = first.revision();
        for view in [&mut first, &mut second] {
            if bottom {
                view.scroll(ScrollNavigation::Bottom).unwrap();
            } else {
                view.clear_selection().unwrap();
            }
            let revision = view.revision();
            assert_eq!(revision, previous.wrapping_add(1));
            let frame = view.frame().unwrap();
            assert_eq!(frame.revision, revision);
            assert_eq!(
                frame
                    .lines
                    .iter()
                    .map(|row| row.revision)
                    .collect::<Vec<_>>(),
                rows
            );
            assert_eq!(view.viewport_offset().unwrap(), 0);
            assert_eq!(view.selection_text().unwrap(), "");
        }
        assert!(Rc::ptr_eq(&first.replica, &second.replica));
        assert!(Rc::ptr_eq(
            first.shared_frame.as_ref().unwrap(),
            second.shared_frame.as_ref().unwrap()
        ));
    }
    assert_eq!(owner.revision(), owner_revision);
}

#[test]
fn shared_captures_keep_different_overscan_requests() {
    let mut owner = session(12, 2);
    owner.feed(b"first\r\nsecond\r\nthird").unwrap();
    let mut overscan = owner.view().unwrap();
    let mut viewport = owner.view().unwrap();
    let options = FrameOptions {
        overscan_above: 1,
        ..FrameOptions::default()
    };
    assert_eq!(
        overscan.frame_with_options(options).unwrap().overscan_above,
        1
    );
    assert_eq!(viewport.frame().unwrap().overscan_above, 0);
    owner.feed(b"\rchanged").unwrap();
    let frame = overscan.frame_with_options(options).unwrap();
    assert_eq!(frame.overscan_above, 1);
    assert_eq!(frame.lines[1].cells[0].text, "c");
    let frame = viewport.frame().unwrap();
    assert_eq!(frame.overscan_above, 0);
    assert_eq!(frame.lines[1].cells[0].text, "c");
}

#[test]
fn observers_keep_independent_anchors_and_selection_after_output() {
    let mut owner = session(12, 2);
    owner.feed(b"first\r\nsecond\r\nthird").unwrap();
    let mut history = owner.view().unwrap();
    let mut tail = owner.view().unwrap();
    history.scroll(ScrollNavigation::Top).unwrap();
    assert_eq!(history.select(word(0, 0)).unwrap(), "first");
    owner.feed(b"\r\nfourth").unwrap();
    assert_eq!(history.selection_text().unwrap(), "first");
    assert!(
        history
            .read(crate::ReadScope::Viewport, crate::ReadFormat::Plain)
            .unwrap()
            .starts_with("first")
    );
    assert_eq!(tail.viewport_offset().unwrap(), 0);
    assert!(
        tail.read(crate::ReadScope::Viewport, crate::ReadFormat::Plain)
            .unwrap()
            .contains("fourth")
    );
    assert_eq!(history.search("first", None).unwrap().total_matches, 1);
    assert_eq!(tail.search("fourth", None).unwrap().total_matches, 1);
}

#[test]
fn detaching_preserves_partial_input_reflow_and_owner_drop() {
    let mut owner = session(12, 2);
    owner.feed(b"first\r\nsecond\r\nthird").unwrap();
    let mut history = owner.view().unwrap();
    let mut first_tail = owner.view().unwrap();
    let mut second_tail = owner.view().unwrap();
    owner.feed(b"\xe2").unwrap();
    history.scroll(ScrollNavigation::Top).unwrap();
    assert_eq!(history.select(word(0, 0)).unwrap(), "first");
    owner.feed(b"\x82\xac\r\nfourth").unwrap();
    assert_eq!(history.selection_text().unwrap(), "first");
    let screen = owner.screen_text().unwrap();
    for view in [&history, &first_tail, &second_tail] {
        assert_eq!(view.screen_text().unwrap(), screen);
    }
    owner.resize(6, 3, 1, 1).unwrap();
    let screen = owner.screen_text().unwrap();
    for view in [&mut history, &mut first_tail, &mut second_tail] {
        assert_eq!(view.screen_text().unwrap(), screen);
        let frame = view.frame().unwrap();
        assert_eq!((frame.columns, frame.rows), (6, 3));
    }
    drop(owner);
    // Detach a still-shared replica after its feed registry has gone away.
    first_tail.scroll(ScrollNavigation::Top).unwrap();
    assert_eq!(first_tail.select(word(0, 0)).unwrap(), "first");
    assert_eq!(second_tail.selection_text().unwrap(), "");
    assert_eq!(second_tail.viewport_offset().unwrap(), 0);
    assert_eq!(first_tail.search("first", None).unwrap().total_matches, 1);
    assert_eq!(second_tail.search("fourth", None).unwrap().total_matches, 1);
    assert!(
        first_tail
            .search("first", Some("next"))
            .unwrap()
            .selected
            .is_some()
    );
    assert!(
        second_tail
            .search("fourth", Some("next"))
            .unwrap()
            .selected
            .is_some()
    );
}

#[test]
fn rebinding_one_shared_view_does_not_change_another_revision() {
    let mut owner = session(12, 2);
    owner.feed(b"first\r\nsecond\r\nthird").unwrap();
    let mut first = owner.view().unwrap();
    let second = owner.view().unwrap();
    let revision = second.revision();
    first.bind(&owner).unwrap();
    assert_ne!(first.revision(), revision);
    assert_eq!(second.revision(), revision);
    first.scroll(ScrollNavigation::Top).unwrap();
    first.select(word(0, 0)).unwrap();
    assert_eq!(second.viewport_offset().unwrap(), 0);
    assert_eq!(second.selection_text().unwrap(), "");
}

#[test]
fn continuation_and_reflow_follow_the_source() {
    let mut owner = session(12, 2);
    owner.feed(b"\xe2").unwrap();
    let mut view = owner.view().unwrap();
    owner.feed(b"\x82\xacabcdefgh").unwrap();
    assert_eq!(view.screen_text().unwrap(), owner.screen_text().unwrap());
    owner.resize(4, 3, 1, 1).unwrap();
    let frame = view.frame().unwrap();
    assert_eq!((frame.columns, frame.rows), (4, 3));
    assert_eq!(view.screen_text().unwrap(), owner.screen_text().unwrap());
}

#[test]
fn replicas_keep_storage_limits_without_file_access() {
    let mut owner = Session::replay(SessionOptions {
        columns: 8,
        rows: 2,
        cell_width: 1,
        cell_height: 1,
        scrollback_max_bytes: Some(32 * 1024),
        scrollback_max_lines: Some(2),
        image_storage_limit: 0,
        image_file_access: true,
        image_temp_file_access: true,
        image_shared_memory_access: true,
        ..SessionOptions::default()
    })
    .unwrap();
    let view = owner.view().unwrap();
    for _ in 0..100 {
        owner.feed(b"row\r\n").unwrap();
    }
    assert_eq!(
        view.read(crate::ReadScope::History, crate::ReadFormat::Plain)
            .unwrap(),
        owner
            .read(crate::ReadScope::History, crate::ReadFormat::Plain)
            .unwrap()
    );
    let replica = view.replica.borrow();
    assert_eq!(replica.terminal.kitty_image_storage_limit().unwrap(), 0);
    assert!(!replica.terminal.is_kitty_image_from_file_allowed().unwrap());
    assert!(
        !replica
            .terminal
            .is_kitty_image_from_shared_mem_allowed()
            .unwrap()
    );
    assert!(
        replica
            .terminal
            .kitty_image_temp_file_dir()
            .unwrap()
            .is_none()
    );
}

#[test]
fn rebinding_drops_old_content_and_subscriptions() {
    let mut first = session(12, 2);
    let mut second = session(12, 2);
    first.feed(b"private").unwrap();
    second.feed(b"other").unwrap();
    let mut view = first.view().unwrap();
    view.select(word(0, 0)).unwrap();
    view.search("private", None).unwrap();
    let old_id = view.source_id();
    let old_revision = view.revision();
    let old_image_screen = view.frame().unwrap().image_screen;
    view.bind(&second).unwrap();
    assert!(view.source_id() != old_id);
    assert!(view.source_id() == second.id());
    assert_ne!(view.revision(), old_revision);
    assert_eq!(view.selection_text().unwrap(), "");
    assert!(view.search("private", Some("next")).is_err());
    first.feed(b" secret").unwrap();
    let text = view.screen_text().unwrap();
    assert!(text.contains("other"));
    assert!(!text.contains("private"));
    assert!(!text.contains("secret"));
    assert_ne!(view.frame().unwrap().image_screen, old_image_screen);
}

#[test]
fn skipped_changes_preserve_each_observers_row_revisions() {
    let mut owner = session(12, 2);
    owner.feed(b"original").unwrap();
    let mut fast = owner.view().unwrap();
    let mut slow = owner.view().unwrap();
    let initial = fast.frame().unwrap().lines[0].revision;
    assert_eq!(slow.frame().unwrap().lines[0].revision, initial);
    owner.feed(b"\rmodified").unwrap();
    let changed = fast.frame().unwrap().lines[0].revision;
    assert_ne!(changed, initial);
    owner.feed(b"\roriginal").unwrap();
    assert_ne!(fast.frame().unwrap().lines[0].revision, changed);
    let frame = slow.frame().unwrap();
    assert_eq!(frame.lines[0].revision, initial);
    assert_eq!(frame.lines[0].cells[0].text, "o");
}

#[test]
fn shared_frames_preserve_graphemes_spacers_and_blanks_after_reuse() {
    let mut owner = session(12, 2);
    let mut first = owner.view().unwrap();
    let mut second = owner.view().unwrap();
    for text in ["", "a界e\u{301}", "x", "👩‍👩‍👧‍👧", ""] {
        owner
            .feed(format!("\x1b[H\x1b[2J{text}").as_bytes())
            .unwrap();
        let source = owner.frame().unwrap();
        for view in [&mut first, &mut second] {
            let frame = view.frame().unwrap();
            assert_eq!(frame.lines[0].cells, source.lines[0].cells);
            assert_eq!(frame.lines[1].cells[0].text, " ");
        }
    }
}
