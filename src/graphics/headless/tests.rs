use super::*;
use crate::{SelectionInput, SessionOptions, Theme};
use base64::{Engine as _, engine::general_purpose::STANDARD};

fn renderer() -> Renderer {
    Renderer::new(RenderOptions {
        padding: 2,
        ..Default::default()
    })
    .unwrap()
}

fn session() -> Session {
    let mut session = Session::replay(SessionOptions {
        columns: 6,
        rows: 2,
        cell_width: 10,
        cell_height: 22,
        shell_integration: false,
        ..Default::default()
    })
    .unwrap();
    session
        .set_theme(&Theme {
            background: Some(0x102030),
            ..Default::default()
        })
        .unwrap();
    session
}

fn pixel(screenshot: &Screenshot, x: u32, y: u32) -> &[u8] {
    let start = ((y * screenshot.width() + x) * 4) as usize;
    &screenshot.rgba()[start..start + 4]
}

#[test]
fn native_colors_selection_cursor_and_png_round_trip() {
    let renderer = renderer();
    let mut session = session();
    session
        .feed(b"\x1b[48;2;201;32;48m \x1b[0m\x1b[?25l")
        .unwrap();
    let mut view = session.view().unwrap();
    view.select(SelectionInput {
        kind: "range".into(),
        column: 2,
        row: 0,
        end_column: Some(2),
        end_row: Some(0),
        rectangle: false,
    })
    .unwrap();
    let image = renderer.render_view(&mut view).unwrap();
    assert_eq!((image.width(), image.height()), (64, 48));
    assert_eq!(pixel(&image, 0, 0), &[16, 32, 48, 255]);
    assert_eq!(pixel(&image, 5, 5), &[201, 32, 48, 255]);
    assert_eq!(pixel(&image, 25, 5), &[54, 79, 115, 255]);
    assert_eq!(
        pixel(&renderer.render_session(&mut session).unwrap(), 25, 5),
        &[16, 32, 48, 255]
    );
    assert!(image.rgba().chunks_exact(4).all(|pixel| pixel[3] == 255));
    let decoded = tiny_skia::Pixmap::decode_png(&image.png().unwrap()).unwrap();
    assert_eq!(decoded.data(), image.rgba());
    session.feed(b"\x1b[2;2H\x1b[2 q\x1b[?25h").unwrap();
    assert_eq!(
        pixel(&renderer.render_session(&mut session).unwrap(), 15, 25),
        &[255, 255, 255, 255]
    );
}

#[test]
fn native_unicode_widths_preserve_cell_geometry() {
    let renderer = renderer();
    let mut session = session();
    session
        .feed("\x1b[48;2;9;80;160m界e\u{301}\x1b[0m\x1b[?25l".as_bytes())
        .unwrap();
    let frame = session.frame().unwrap();
    assert_eq!(frame.lines[0].cells[0].width, 2);
    assert_eq!(frame.lines[0].cells[1].width, 0);
    assert_eq!(frame.lines[0].cells[2].text, "e\u{301}");
    let frame_image = renderer.render_frame(&frame).unwrap();
    let image = renderer.render_session(&mut session).unwrap();
    for x in [5, 15, 25] {
        // Sample the cell edge, not a glyph pixel.
        assert_eq!(pixel(&image, x, 23), &[9, 80, 160, 255]);
    }
    assert_eq!(pixel(&image, 35, 5), &[16, 32, 48, 255]);
    assert_eq!(image.rgba(), frame_image.rgba());
}

#[test]
fn kitty_placements_survive_independent_view_and_crop() {
    let renderer = renderer();
    let mut session = session();
    let pixels = STANDARD.encode([255, 0, 0, 255, 0, 255, 0, 255]);
    session
        .feed(format!("\x1b_Ga=T,f=32,s=2,v=1,c=2,r=1;{pixels}\x1b\\\x1b[?25l").as_bytes())
        .unwrap();
    let mut view = session.view().unwrap();
    let image = renderer.render_view(&mut view).unwrap();
    let left = pixel(&image, 4, 10);
    let right = pixel(&image, 19, 10);
    assert!(left[0] > 200 && left[1] < 50, "{left:?}");
    assert!(right[1] > 200 && right[0] < 50, "{right:?}");
    assert_eq!(
        image.rgba(),
        renderer.render_session(&mut session).unwrap().rgba()
    );
    let mut frame = Frame {
        columns: 1,
        rows: 1,
        ..Default::default()
    };
    assert!(renderer.render_frame(&frame).is_ok());
    frame.placements.push(crate::ImagePlacement {
        generation: 0,
        image_id: 1,
        placement_id: 0,
        layer: "above_text",
        z: 0,
        column: 0,
        row: 0,
        offset_x: 0,
        offset_y: 0,
        width: 10,
        height: 22,
        source_x: 1,
        source_y: 0,
        source_width: 1,
        source_height: 1,
    });
    assert!(renderer.render_frame(&frame).is_err());
    let mut cropped_session = self::session();
    cropped_session
        .feed(
            format!("\x1b_Ga=T,f=32,s=2,v=1,c=1,r=1,x=1,y=0,w=1,h=1;{pixels}\x1b\\\x1b[?25l")
                .as_bytes(),
        )
        .unwrap();
    let crop = renderer.render_session(&mut cropped_session).unwrap();
    let cropped = pixel(&crop, 7, 12);
    assert!(cropped[1] > 240 && cropped[0] < 15, "{cropped:?}");
    let mut translucent_session = self::session();
    let pixels = STANDARD.encode([255, 0, 0, 128]);
    translucent_session
        .feed(format!("\x1b_Ga=T,f=32,s=1,v=1,c=1,r=1;{pixels}\x1b\\\x1b[?25l").as_bytes())
        .unwrap();
    let translucent = renderer.render_session(&mut translucent_session).unwrap();
    let blended = pixel(&translucent, 7, 12);
    assert!(
        blended[0].abs_diff(188) <= 1
            && blended[1].abs_diff(20) <= 1
            && blended[2].abs_diff(32) <= 1
            && blended[3] == 255,
        "{blended:?}"
    );
}

#[test]
fn invalid_geometry_and_allocation_limits_fail_before_rendering() {
    assert!(
        Renderer::new(RenderOptions {
            font_size: f32::NAN,
            ..Default::default()
        })
        .is_err()
    );
    assert!(
        Renderer::new(RenderOptions {
            cell_width: 0,
            ..Default::default()
        })
        .is_err()
    );
    assert!(
        Renderer::new(RenderOptions {
            load_system_fonts: false,
            ..Default::default()
        })
        .is_err()
    );
    let mut renderer = renderer();
    renderer.options.max_pixels = 1;
    let error = renderer
        .render_frame(&Frame {
            columns: 6,
            rows: 2,
            ..Default::default()
        })
        .err()
        .unwrap();
    assert_eq!(error.kind(), ErrorKind::LimitExceeded);
    let error = renderer
        .render_frame(&Frame {
            columns: u32::MAX,
            rows: u32::MAX,
            ..Default::default()
        })
        .err()
        .unwrap();
    assert_eq!(error.kind(), ErrorKind::LimitExceeded);
    renderer.options.max_pixels = 1024;
    renderer.options.max_svg_bytes = 1;
    assert_eq!(
        renderer
            .render_frame(&Frame {
                columns: 1,
                rows: 1,
                ..Default::default()
            })
            .err()
            .unwrap()
            .kind(),
        ErrorKind::LimitExceeded
    );
}

#[test]
fn incremental_targets_preserve_independent_views_and_redraw_padding() {
    let renderer = renderer();
    let mut session = session();
    session.feed(b"first\r\nsecond\x1b[?25l").unwrap();
    let mut view = session.view().unwrap();
    let mut selected = renderer.target();
    let mut live = renderer.target();
    selected.render_view(&mut view).unwrap();
    live.render_session(&mut session).unwrap();
    view.select(SelectionInput {
        kind: "range".into(),
        column: 0,
        row: 0,
        end_column: Some(2),
        end_row: Some(0),
        rectangle: false,
    })
    .unwrap();
    assert_eq!(
        selected.render_view(&mut view).unwrap().rgba(),
        renderer.render_view(&mut view).unwrap().rgba()
    );
    session.feed(b"\x1b[1;1Hnew\x1b[2;3H\x1b[?25h").unwrap();
    assert_eq!(
        live.render_session(&mut session).unwrap().rgba(),
        renderer.render_session(&mut session).unwrap().rgba()
    );
    session
        .set_theme(&Theme {
            background: Some(0x284868),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        live.render_session(&mut session).unwrap().rgba(),
        renderer.render_session(&mut session).unwrap().rgba()
    );
    assert_eq!(pixel(live.screenshot().unwrap(), 0, 0), &[40, 72, 104, 255]);
    selected.invalidate();
    assert_eq!(
        selected.render_session(&mut session).unwrap().rgba(),
        live.screenshot().unwrap().rgba()
    );
    for (columns, rows) in [(1, 1), (17, 5), (6, 2)] {
        let options = renderer.options();
        session
            .resize(columns, rows, options.cell_width, options.cell_height)
            .unwrap();
        let image = live.render_session(&mut session).unwrap();
        assert_eq!(
            (image.width(), image.height()),
            options.dimensions(columns, rows).unwrap()
        );
        assert_eq!(
            image.rgba(),
            renderer.render_session(&mut session).unwrap().rgba()
        );
    }
}

#[test]
fn rectangle_fills_preserve_clipping_coverage_and_alpha() {
    let mut actual = Pixmap::new(10, 9).unwrap();
    actual.fill(tiny_skia::Color::from_rgba8(13, 27, 39, 128));
    let mut expected = actual.clone();
    for (x, y, width, height, opacity) in [
        (0.0, 0.0, 5.0, 4.0, 255),
        (-3.0, -2.0, 6.0, 5.0, 255),
        (4.0, 3.0, 20.0, 10.0, 255),
        (20.0, 0.0, 2.0, 3.0, 255),
        (0.25, 1.75, 4.5, 3.5, 255),
        (1.0, 0.0, 3.0, 6.0, 127),
    ] {
        let rect = Rectangle {
            x,
            y,
            width,
            height,
            color: 0xc08040,
            opacity,
        };
        rectangles(&mut actual, std::slice::from_ref(&rect), 1);
        let left = (x + 1.0).max(1.0);
        let top = (y + 1.0).max(1.0);
        let right = (x + width + 1.0).min(9.0);
        let bottom = (y + height + 1.0).min(8.0);
        let source = [192, 128, 64].map(fast_srgb8::srgb8_to_f32);
        for py in top.floor() as usize..bottom.ceil() as usize {
            for px in left.floor() as usize..right.ceil() as usize {
                let alpha = f32::from(opacity) / 255.0
                    * (right.min(px as f32 + 1.0) - left.max(px as f32)).max(0.0)
                    * (bottom.min(py as f32 + 1.0) - top.max(py as f32)).max(0.0);
                let start = (py * 10 + px) * 4;
                blend_pixel(&mut expected.data_mut()[start..start + 4], source, alpha);
            }
        }
        assert_eq!(actual.data(), expected.data());
    }
}
