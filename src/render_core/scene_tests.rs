use super::*;
use crate::{FrameRow, Session, SessionOptions};
use std::cell::RefCell;

fn scene(options: RenderOptions) -> Scene {
    let resources = Rc::new(RefCell::new(TextResources::new(&options).unwrap()));
    Scene::new(resources, options)
}

#[test]
fn captured_frames_apply_geometry_selection_and_cursor_options() {
    let options = RenderOptions {
        cell_width: 13,
        cell_height: 27,
        baseline: 21.0,
        font_size: 19.0,
        padding: 7,
        selection_background: 0x123456,
        selection_foreground: 0xfedcba,
        show_cursor: false,
        ..Default::default()
    };
    let mut scene = scene(options);
    let mut frame = Frame {
        columns: 3,
        rows: 1,
        background: 0x222222,
        cursor: Cursor {
            visible: true,
            style: "block",
            ..Default::default()
        },
        lines: vec![FrameRow {
            viewport_y: 0,
            cells: vec![
                FrameCell {
                    text: "A".into(),
                    width: 1,
                    selected: true,
                    ..Default::default()
                },
                FrameCell {
                    text: "B".into(),
                    width: 1,
                    fg: 0xffffff,
                    ..Default::default()
                },
                FrameCell {
                    text: "C".into(),
                    width: 1,
                    invisible: true,
                    ..Default::default()
                },
            ],
            ..Default::default()
        }],
        ..Default::default()
    };
    scene.update(Source::Frame(&frame)).unwrap();
    assert_eq!((scene.width, scene.height), (53, 41));
    assert_eq!(scene.rows[0].backgrounds[0].color, 0x123456);
    assert_eq!(scene.rows[0].text[0].color, 0xfedcba);
    assert_eq!(scene.rows[0].text[1].x, 13.0);
    assert_eq!(scene.rows[0].text[1].width, 13.0);
    assert!(scene.rows[0].cursor.is_none());
    // Detached frames must repaint even when callers preserve the revision.
    frame.lines[0].cells[0].selected = false;
    scene.update(Source::Frame(&frame)).unwrap();
    assert_eq!(scene.dirty, vec![0]);
    assert_ne!(scene.rows[0].text[0].color, 0xfedcba);
}

#[test]
fn live_deltas_and_rebind_refresh_only_the_bound_scene() {
    let mut first = Session::replay(SessionOptions {
        columns: 8,
        rows: 2,
        ..Default::default()
    })
    .unwrap();
    first.feed(b"old").unwrap();
    let mut second = Session::replay(SessionOptions {
        columns: 8,
        rows: 2,
        ..Default::default()
    })
    .unwrap();
    second.feed(b"\x1b[31mnew").unwrap();
    let mut view = first.view().unwrap();
    let mut scene = scene(RenderOptions {
        show_cursor: false,
        ..Default::default()
    });
    scene.update(Source::View(&mut view)).unwrap();
    let old = scene.rows[0].text[0].buffer.clone();
    scene.update(Source::View(&mut view)).unwrap();
    assert!(scene.dirty.is_empty());
    first.feed(b"\r\x1b[32mnow").unwrap();
    scene.update(Source::View(&mut view)).unwrap();
    assert_eq!(scene.dirty, vec![0]);
    assert!(!Rc::ptr_eq(&old, &scene.rows[0].text[0].buffer));
    let current = scene.rows[0].text[0].buffer.clone();
    view.bind(&second).unwrap();
    scene.update(Source::View(&mut view)).unwrap();
    assert_eq!(scene.dirty, vec![0, 1]);
    assert!(!Rc::ptr_eq(&current, &scene.rows[0].text[0].buffer));
    scene.invalidate();
    scene.update(Source::View(&mut view)).unwrap();
    assert_eq!(scene.dirty, vec![0, 1]);
}

#[test]
fn scene_work_budget_rejects_input_before_populating_rows() {
    let mut scene = scene(RenderOptions {
        max_svg_bytes: 1024,
        ..Default::default()
    });
    let frame = Frame {
        columns: 2,
        rows: 1,
        lines: vec![FrameRow {
            cells: vec![FrameCell {
                text: "a".repeat(1024),
                width: 1,
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    };
    assert_eq!(
        scene.update(Source::Frame(&frame)).unwrap_err().kind(),
        ErrorKind::LimitExceeded
    );
    assert!(scene.rows.is_empty());
    assert!(!scene.initialized);
}
