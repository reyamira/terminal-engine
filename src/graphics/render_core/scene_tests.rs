use super::*;
use crate::{FrameRow, Session, SessionOptions};
use std::cell::RefCell;

fn scene(options: RenderOptions) -> Scene {
    let resources = Rc::new(RefCell::new(TextResources::new(&options).unwrap()));
    Scene::new(resources, options)
}

#[cfg(feature = "render-gpu")]
#[test]
fn cell_animation_updates_only_changed_rows_and_rejects_partial_frames() -> Result<()> {
    let mut session = Session::replay(SessionOptions {
        columns: 12,
        rows: 4,
        ..Default::default()
    })?;
    session.feed(b"before\r\nAAA label\r\nBBB state\r\n$ ")?;
    let mut scene = scene(RenderOptions {
        show_cursor: false,
        ..Default::default()
    });
    scene.track_font_text = true;
    scene.update(Source::Session(&mut session))?;
    let id = scene.cell_regions.add(&mut session, 0, 1, 3, 2)?;
    let first = ["\x1b[38;2;12;34;56m###\x1b[0m", "   "];
    scene.cell_regions.set_frame(id, &first)?;
    scene.update(Source::Session(&mut session))?;
    assert_eq!(scene.dirty, [1, 2]);
    assert_eq!(scene.rows[1].text[0].color, 0x0c2238);
    // Substitutes replace the static text. Blank cells never ask for a font.
    assert_eq!(scene.rows[1].font_text.as_deref(), Some("###label"));
    assert_eq!(scene.rows[2].font_text.as_deref(), Some("state"));
    scene.cell_regions.set_frame(id, &first)?;
    for bad in [
        "ab",
        "abcd",
        "a\nb",
        "a界b",
        "\x1b[38;2;0;0;256mabc",
        "\x1b[2Jabc",
    ] {
        assert!(scene.cell_regions.set_frame(id, &["...", bad]).is_err());
    }
    scene.update(Source::Session(&mut session))?;
    assert!(scene.dirty.is_empty());
    scene.cell_regions.set_frame(id, &[first[0], "***"])?;
    scene.update(Source::Session(&mut session))?;
    assert_eq!(scene.dirty, [2]);
    assert_eq!(session.screen_text()?, "before\nAAA label\nBBB state\n$");
    Ok(())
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

#[cfg(feature = "render-cpu")]
#[test]
fn overlapping_sprite_covers_underline_without_hiding_other_decorations() {
    let options = RenderOptions {
        padding: 0,
        show_cursor: false,
        ..Default::default()
    };
    let cell_width = options.cell_width;
    let renderer = crate::headless::Renderer::new(options).unwrap();
    let mut frame = Frame {
        columns: 2,
        rows: 1,
        lines: vec![FrameRow {
            viewport_y: 0,
            cells: ["█", " "]
                .into_iter()
                .map(|text| FrameCell {
                    text: text.into(),
                    width: 1,
                    fg: 0x00ff00,
                    underline_color: Some(0xff0000),
                    strikethrough: true,
                    overline: true,
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }],
        ..Default::default()
    };
    for underline in ["single", "double", "curly", "dotted", "dashed"] {
        for cell in &mut frame.lines[0].cells {
            cell.underline = underline;
        }
        let image = renderer.render_frame(&frame).unwrap();
        let stride = image.width() as usize * 4;
        let cell_bytes = cell_width as usize * 4;
        let mut visible_underline = false;
        for row in image.rgba().chunks_exact(stride) {
            assert!(
                row[..cell_bytes]
                    .chunks_exact(4)
                    .all(|pixel| pixel == [0, 255, 0, 255]),
                "{underline} must not cover the full-block glyph"
            );
            visible_underline |= row[cell_bytes..].chunks_exact(4).any(|pixel| pixel[0] > 0);
        }
        assert!(
            visible_underline,
            "{underline} must remain visible in a blank cell"
        );
        assert_eq!(
            &image.rgba()[cell_bytes..cell_bytes + 4],
            &[0, 255, 0, 255],
            "overline must retain its foreground order"
        );
    }
}

#[test]
fn hyperlink_hover_tracks_wrapped_native_spans_and_independent_views() {
    let mut session = Session::replay(SessionOptions {
        columns: 6,
        rows: 3,
        ..Default::default()
    })
    .unwrap();
    session
        .feed(b"\x1b[?25l\x1b]8;;https://example.test\x1b\\abcdefgh\x1b]8;;\x1b\\")
        .unwrap();
    let mut view = session.view().unwrap();
    let options = RenderOptions {
        show_cursor: false,
        ..Default::default()
    };
    let mut hovered = scene(options.clone());
    let mut other = scene(options);
    hovered.update(Source::View(&mut view)).unwrap();
    other.update(Source::Session(&mut session)).unwrap();
    assert!(hovered.rows.iter().all(|row| row.underlines.is_empty()));
    assert!(hovered.hyperlink.set(Some((1, 1))));
    hovered.update(Source::View(&mut view)).unwrap();
    assert_eq!(hovered.dirty, vec![0, 1]);
    assert!(!hovered.rows[0].underlines.is_empty());
    assert!(!hovered.rows[1].underlines.is_empty());
    assert!(hovered.rows[2].underlines.is_empty());
    other.update(Source::Session(&mut session)).unwrap();
    assert!(other.dirty.is_empty());
    assert!(other.rows.iter().all(|row| row.underlines.is_empty()));
    hovered.update(Source::View(&mut view)).unwrap();
    assert!(hovered.dirty.is_empty());
    hovered.hyperlink.set(Some((5, 2)));
    hovered.update(Source::View(&mut view)).unwrap();
    assert_eq!(hovered.dirty, vec![0, 1]);
    assert!(hovered.rows.iter().all(|row| row.underlines.is_empty()));
    hovered.hyperlink.set(Some((0, 0)));
    hovered.update(Source::View(&mut view)).unwrap();
    session.feed(b"\x1b[1;1H\x1b[2K").unwrap();
    hovered.update(Source::View(&mut view)).unwrap();
    assert!(hovered.rows.iter().all(|row| row.underlines.is_empty()));
}

#[test]
fn hyperlink_hover_keeps_selection_search_and_native_decoration_colors() {
    let mut session = Session::replay(SessionOptions {
        columns: 12,
        rows: 2,
        ..Default::default()
    })
    .unwrap();
    session
        .feed(b"\x1b[?25l\x1b]8;;https://example.test\x1b\\find\x1b]8;;\x1b\\")
        .unwrap();
    session.search("find", None).unwrap();
    let options = RenderOptions {
        show_cursor: false,
        selection_foreground: 0x123456,
        selection_background: 0xabcdef,
        ..Default::default()
    };
    let mut scene = scene(options);
    scene.hyperlink.set(Some((0, 0)));
    scene.update(Source::Session(&mut session)).unwrap();
    let search_color = scene.rows[0].text[0].color;
    assert!(
        scene.rows[0]
            .underlines
            .iter()
            .all(|line| line.color == search_color)
    );
    session
        .select(crate::SelectionInput {
            kind: "range".into(),
            column: 0,
            row: 0,
            end_column: Some(3),
            end_row: Some(0),
            rectangle: false,
        })
        .unwrap();
    scene.update(Source::Session(&mut session)).unwrap();
    assert_eq!(scene.rows[0].text[0].color, 0x123456);
    assert!(
        scene.rows[0]
            .underlines
            .iter()
            .all(|line| line.color == 0x123456)
    );
    scene.hyperlink.set(None);
    scene.update(Source::Session(&mut session)).unwrap();
    assert_eq!(scene.dirty, vec![0]);
    assert!(scene.rows[0].underlines.is_empty());
    assert_eq!(scene.rows[0].text[0].color, 0x123456);
    session.clear_selection().unwrap();
    session.search("", None).unwrap();
    session
        .feed(b"\r\x1b]8;;https://example.test\x1b\\\x1b[4:3;58:2::230:120:10mfind\x1b[0m\x1b]8;;\x1b\\")
        .unwrap();
    scene.update(Source::Session(&mut session)).unwrap();
    let native = scene.rows[0]
        .underlines
        .iter()
        .map(|line| {
            (
                line.x,
                line.y,
                line.width,
                line.height,
                line.color,
                line.opacity,
            )
        })
        .collect::<Vec<_>>();
    assert!(!native.is_empty());
    scene.hyperlink.set(Some((0, 0)));
    scene.update(Source::Session(&mut session)).unwrap();
    assert_eq!(
        native,
        scene.rows[0]
            .underlines
            .iter()
            .map(|line| (
                line.x,
                line.y,
                line.width,
                line.height,
                line.color,
                line.opacity
            ))
            .collect::<Vec<_>>()
    );
}

#[test]
fn hyperlink_hover_wide_tail_does_not_cross_hard_line_boundaries() {
    let mut session = Session::replay(SessionOptions {
        columns: 4,
        rows: 2,
        ..Default::default()
    })
    .unwrap();
    session
        .feed("\x1b[?25l\x1b]8;;https://example.test\x1b\\界ab\r\n界\x1b]8;;\x1b\\".as_bytes())
        .unwrap();
    let mut scene = scene(RenderOptions {
        show_cursor: false,
        ..Default::default()
    });
    scene.hyperlink.set(Some((1, 0)));
    scene.update(Source::Session(&mut session)).unwrap();
    assert!(!scene.rows[0].underlines.is_empty());
    assert!(scene.rows[1].underlines.is_empty());
    assert!(scene.hyperlink.contains(0, 0, 2));
    scene.hyperlink.set(Some((1, 1)));
    scene.update(Source::Session(&mut session)).unwrap();
    assert_eq!(scene.dirty, vec![0, 1]);
    assert!(scene.rows[0].underlines.is_empty());
    assert!(!scene.rows[1].underlines.is_empty());
    assert!(scene.hyperlink.contains(0, 1, 2));
}

#[test]
fn retained_cursor_focus_and_visibility_are_local_to_each_view() {
    let mut session = Session::replay(SessionOptions {
        columns: 4,
        rows: 2,
        ..Default::default()
    })
    .unwrap();
    session.feed(b"\x1b[5 q").unwrap();
    let mut first_view = session.view().unwrap();
    let mut second_view = session.view().unwrap();
    let mut first = scene(RenderOptions::default());
    let mut second = scene(RenderOptions::default());
    first.update(Source::View(&mut first_view)).unwrap();
    second.update(Source::View(&mut second_view)).unwrap();
    let now = web_time::Instant::now();
    first.cursor_policy.set_focused(false, now);
    first.update(Source::View(&mut first_view)).unwrap();
    assert_eq!(first.dirty, vec![0]);
    assert_eq!(
        first.cursor_policy.render_state().shape,
        Some(super::super::CursorShape::Hollow)
    );
    assert_eq!(first.next_deadline(), None);
    second.update(Source::View(&mut second_view)).unwrap();
    assert!(second.dirty.is_empty());
    assert_eq!(
        second.cursor_policy.render_state().shape,
        Some(super::super::CursorShape::Bar)
    );
    assert!(second.next_deadline().is_some());
    first.cursor_policy.set_visible(false, now);
    first.update(Source::View(&mut first_view)).unwrap();
    assert_eq!(first.dirty, vec![0]);
    assert_eq!(first.cursor_policy.render_state().shape, None);
    assert_eq!(first.next_deadline(), None);
}
