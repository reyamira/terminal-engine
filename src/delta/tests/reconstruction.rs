use super::*;
use crate::{FrameOptions, ScrollNavigation, SelectionInput};

#[test]
fn reconstructs_cells_cursor_and_metadata() {
    let mut session = session(12, 3);
    let mut cursor = FrameDeltaCursor::new();
    let mut reconstructed = None;
    apply(
        &mut reconstructed,
        session.frame_delta(&mut cursor).unwrap(),
    );
    assert_session_frame(&mut session, &reconstructed);

    session
        .feed("A界e\u{301}\x1b[31mR\x1b[0m".as_bytes())
        .unwrap();
    session.set_preedit("composition").unwrap();
    apply(
        &mut reconstructed,
        session.frame_delta(&mut cursor).unwrap(),
    );
    assert_session_frame(&mut session, &reconstructed);

    session.feed(b"\x1b[2;3H\x1b[?25l").unwrap();
    apply(
        &mut reconstructed,
        session.frame_delta(&mut cursor).unwrap(),
    );
    assert_session_frame(&mut session, &reconstructed);
    let unchanged = session.frame_delta(&mut cursor).unwrap();
    assert!(unchanged.rows.is_empty());
    assert!(unchanged.placements.is_none());
    apply(&mut reconstructed, unchanged);
    assert_session_frame(&mut session, &reconstructed);
}

#[test]
fn scroll_and_overscan_reconstruct_without_row_identity_aliases() {
    let mut session = session(8, 3);
    session
        .feed(b"zero\r\none\r\ntwo\r\nthree\r\nfour\r\nfive\r\nsix")
        .unwrap();
    let mut cursor = FrameDeltaCursor::new();
    let mut reconstructed = None;
    let options = FrameOptions {
        overscan_above: 2,
        overscan_below: 2,
    };
    for navigation in [
        ScrollNavigation::Bottom,
        ScrollNavigation::Top,
        ScrollNavigation::Row { row: 2 },
        ScrollNavigation::Bottom,
    ] {
        session.scroll(navigation).unwrap();
        let delta = session
            .frame_delta_with_options(&mut cursor, options)
            .unwrap();
        apply(&mut reconstructed, delta);
        assert_eq!(
            reconstructed.as_ref().unwrap(),
            &serde_json::to_value(session.frame_with_options(options).unwrap()).unwrap()
        );
    }
    // Changing captured overscan at the same terminal revision is a reset.
    let delta = session.frame_delta(&mut cursor).unwrap();
    assert!(delta.is_reset());
    apply(&mut reconstructed, delta);
    assert_session_frame(&mut session, &reconstructed);
}

#[test]
fn reconstructs_reused_rows_selection_and_cursor_at_the_same_revision() {
    let mut session = session(2, 2);
    let identity = FrameIdentity::Session { id: session.id() };
    let source = session.frame().unwrap();
    let mut frame = Frame {
        columns: 2,
        rows: 2,
        lines: source
            .lines
            .iter()
            .map(|row| FrameRow {
                index: row.index,
                viewport_y: row.viewport_y,
                id: row.id,
                revision: row.revision,
                cells: vec![crate::model::FrameCell::default()],
                ..FrameRow::default()
            })
            .collect(),
        ..Frame::default()
    };
    let mut cursor = FrameDeltaCursor::new();
    let mut reconstructed = None;
    apply(&mut reconstructed, cursor.capture(identity, &frame));
    frame.lines.swap(0, 1);
    for (index, row) in frame.lines.iter_mut().enumerate() {
        row.index = Some(index as u32);
        row.viewport_y = index as i32;
    }
    let delta = cursor.capture(identity, &frame);
    assert_eq!(delta.rows.len(), 2);
    assert!(
        delta
            .rows
            .iter()
            .all(|row| matches!(row, FrameRowDelta::Reuse { .. }))
    );
    apply(&mut reconstructed, delta);
    assert_eq!(
        reconstructed.as_ref().unwrap(),
        &serde_json::to_value(&frame).unwrap()
    );

    let revision = frame.revision;
    frame.lines[0].cells[0].selected = true;
    let delta = cursor.capture(identity, &frame);
    assert_eq!(delta.rows.len(), 1);
    assert!(matches!(
        delta.rows[0],
        FrameRowDelta::Replace {
            previous_y: Some(0),
            ..
        }
    ));
    apply(&mut reconstructed, delta);
    assert_eq!(
        reconstructed.as_ref().unwrap(),
        &serde_json::to_value(&frame).unwrap()
    );

    frame.cursor = Cursor {
        column: 1,
        row: 1,
        visible: true,
        style: "bar",
        blink: true,
        color: Some(0x123456),
        password_input: true,
        wide_tail: true,
    };
    let delta = cursor.capture(identity, &frame);
    assert!(delta.rows.is_empty());
    assert!(delta.placements.is_none());
    apply(&mut reconstructed, delta);
    assert_eq!(
        reconstructed.as_ref().unwrap(),
        &serde_json::to_value(&frame).unwrap()
    );

    frame.lines[0].cells[0].selected = false;
    let delta = cursor.capture(identity, &frame);
    assert_eq!(delta.rows.len(), 1);
    apply(&mut reconstructed, delta);
    assert_eq!(frame.revision, revision);
    assert_eq!(
        reconstructed.as_ref().unwrap(),
        &serde_json::to_value(&frame).unwrap()
    );
}

#[test]
fn placement_removal_and_storage_changes_reconstruct() {
    let owner = session(1, 1);
    let identity = FrameIdentity::Session { id: owner.id() };
    let mut frame = Frame::default();
    let mut cursor = FrameDeltaCursor::new();
    let mut reconstructed = None;
    apply(&mut reconstructed, cursor.capture(identity, &frame));
    frame.placements.push(ImagePlacement {
        generation: 1,
        image_id: 1,
        placement_id: 1,
        layer: "above_text",
        z: 0,
        column: 0,
        row: 0,
        offset_x: 0,
        offset_y: 0,
        width: 1,
        height: 1,
        source_x: 0,
        source_y: 0,
        source_width: 1,
        source_height: 1,
    });
    frame.image_placements_generation += 1;
    apply(&mut reconstructed, cursor.capture(identity, &frame));
    // Viewport projection can change independently of storage generations.
    frame.placements[0].row = -1;
    frame.placements[0].height = 2;
    frame.placements[0].source_y = 1;
    let delta = cursor.capture(identity, &frame);
    assert!(delta.placements.is_some());
    apply(&mut reconstructed, delta);
    assert_eq!(
        reconstructed.as_ref().unwrap(),
        &serde_json::to_value(&frame).unwrap()
    );
    assert!(cursor.capture(identity, &frame).placements.is_none());
    frame.placements[0].generation += 1;
    let delta = cursor.capture(identity, &frame);
    assert!(delta.placements.is_some());
    apply(&mut reconstructed, delta);
    frame.placements.clear();
    let delta = cursor.capture(identity, &frame);
    assert!(
        delta
            .placements
            .is_some_and(|placements| placements.is_empty())
    );
    apply(&mut reconstructed, delta);
    frame.image_storage_generation += 1;
    let delta = cursor.capture(identity, &frame);
    assert!(
        delta
            .placements
            .is_some_and(|placements| placements.is_empty())
    );
    apply(&mut reconstructed, delta);
    assert_eq!(
        reconstructed.unwrap(),
        serde_json::to_value(&frame).unwrap()
    );
}

#[test]
fn selection_ranges_rectangles_and_clearing_reconstruct() {
    let mut session = session(8, 3);
    session.feed(b"abcdef\r\nghijkl\r\nmnopqr").unwrap();
    let mut cursor = FrameDeltaCursor::new();
    let mut reconstructed = None;
    apply(
        &mut reconstructed,
        session.frame_delta(&mut cursor).unwrap(),
    );
    for (column, row, end_column, end_row, rectangle) in
        [(1, 0, 3, 1, false), (2, 0, 4, 2, true), (4, 1, 5, 1, false)]
    {
        session
            .select(SelectionInput {
                kind: "range".into(),
                column,
                row,
                end_column: Some(end_column),
                end_row: Some(end_row),
                rectangle,
            })
            .unwrap();
        let delta = session.frame_delta(&mut cursor).unwrap();
        assert!(!delta.is_reset());
        apply(&mut reconstructed, delta);
        assert_session_frame(&mut session, &reconstructed);
    }
    session.clear_selection().unwrap();
    apply(
        &mut reconstructed,
        session.frame_delta(&mut cursor).unwrap(),
    );
    assert_session_frame(&mut session, &reconstructed);
    assert!(
        session
            .frame()
            .unwrap()
            .lines
            .iter()
            .flat_map(|row| &row.cells)
            .all(|cell| !cell.selected)
    );
}

#[test]
fn inserted_deleted_and_scrolled_rows_reconstruct() {
    let mut session = session(8, 4);
    session.feed(b"one\r\ntwo\r\nthree\r\nfour").unwrap();
    let mut cursor = FrameDeltaCursor::new();
    let mut reconstructed = None;
    apply(
        &mut reconstructed,
        session.frame_delta(&mut cursor).unwrap(),
    );
    for bytes in [
        b"\x1b[2;1H\x1b[L".as_slice(),
        b"\x1b[2;1H\x1b[M",
        b"\x1b[1S",
        b"\x1b[1T",
        b"\x1b[2;3r\x1b[2;1H\x1b[L",
        b"\x1b[2;1H\x1b[M\x1b[r",
        b"\x1b[4;1H\r\nfive\r\nsix",
    ] {
        session.feed(bytes).unwrap();
        let delta = session.frame_delta(&mut cursor).unwrap();
        assert!(!delta.is_reset());
        apply(&mut reconstructed, delta);
        assert_session_frame(&mut session, &reconstructed);
    }
    for navigation in [
        ScrollNavigation::Top,
        ScrollNavigation::Delta { delta: 1 },
        ScrollNavigation::Bottom,
    ] {
        session.scroll(navigation).unwrap();
        let delta = session.frame_delta(&mut cursor).unwrap();
        assert!(!delta.is_reset());
        apply(&mut reconstructed, delta);
        assert_session_frame(&mut session, &reconstructed);
    }
}
