use super::*;
use crate::{Frame, FrameRow};

#[test]
fn rejects_nonfinite_or_out_of_range_appearance() {
    assert!(Appearance::default().validate().is_ok());
    for value in [f64::NAN, f64::INFINITY, -0.01, 1.01] {
        for appearance in [
            Appearance {
                background_opacity: value,
                ..Default::default()
            },
            Appearance {
                cursor_opacity: value,
                ..Default::default()
            },
            Appearance {
                faint_opacity: value,
                ..Default::default()
            },
        ] {
            assert!(appearance.validate().is_err());
        }
    }
    for minimum_contrast in [f32::NAN, f32::INFINITY, 0.99, 21.01] {
        assert!(
            Appearance {
                minimum_contrast,
                ..Default::default()
            }
            .validate()
            .is_err()
        );
    }
}

#[test]
fn selection_precedes_search_and_resolves_post_inverse_colors() {
    let options = RenderOptions {
        selection_foreground: 0x123456,
        selection_background: 0x654321,
        appearance: Appearance {
            search_foreground: Some(CellColor::CellBackground),
            search_background: Some(CellColor::CellForeground),
            search_selected_foreground: Some(CellColor::Rgb(1, 2, 3)),
            search_selected_background: Some(CellColor::Rgb(4, 5, 6)),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut cell = FrameCell {
        text: "A".into(),
        fg: 0x112233,
        bg: 0xaabbcc,
        inverse: true,
        width: 1,
        ..Default::default()
    };
    assert_eq!(
        options.cell_colors(&cell, Some(SearchHighlight::Match), 0),
        (0xaabbcc, 0x112233, 255, 255)
    );
    assert_eq!(
        options.cell_colors(&cell, Some(SearchHighlight::ActiveMatch), 0),
        (0x010203, 0x040506, 255, 255)
    );
    cell.selected = true;
    assert_eq!(
        options.cell_colors(&cell, Some(SearchHighlight::ActiveMatch), 0),
        (0x123456, 0x654321, 255, 255)
    );
    let mut relative = options;
    relative.appearance.selection_foreground = Some(CellColor::CellBackground);
    relative.appearance.selection_background = Some(CellColor::CellForeground);
    assert_eq!(
        relative.cell_colors(&cell, None, 0),
        (0xaabbcc, 0x112233, 255, 255)
    );
}

#[test]
fn native_opacity_rules_distinguish_explicit_default_background() {
    let options = RenderOptions {
        appearance: Appearance {
            background_opacity: 0.25,
            background_opacity_cells: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut cell = FrameCell {
        fg: 0xffffff,
        bg: 0x123456,
        ..Default::default()
    };
    assert_eq!(options.appearance.background_alpha(), 64);
    assert_eq!(options.cell_colors(&cell, None, cell.bg).3, 0);
    cell.background_explicit = true;
    assert_eq!(options.cell_colors(&cell, None, cell.bg).3, 63);
    cell.inverse = true;
    assert_eq!(options.cell_colors(&cell, None, cell.bg).3, 255);
    cell.inverse = false;
    assert_eq!(
        options
            .cell_colors(&cell, Some(SearchHighlight::Match), cell.bg)
            .3,
        255
    );
    let mut opaque_cells = options;
    opaque_cells.appearance.background_opacity_cells = false;
    assert_eq!(opaque_cells.cell_colors(&cell, None, cell.bg).3, 255);
}

#[test]
fn faint_uses_alpha_for_text_and_explicit_decorations_without_redimming_legacy_frames() {
    let options = RenderOptions::default();
    let mut cell = FrameCell {
        text: "A".into(),
        fg: 0x7f4000,
        pre_faint_foreground: Some(0xff8001),
        bg: 0x0000ff,
        faint: true,
        width: 1,
        ..Default::default()
    };
    assert_eq!(
        options.cell_colors(&cell, None, 0),
        (0xff8001, 0x0000ff, 128, 255)
    );
    assert_eq!(
        options.decoration_color(&cell, None, 0, Some(0x114477)),
        (0x114477, 128)
    );
    cell.pre_faint_foreground = None;
    assert_eq!(
        options.cell_colors(&cell, None, 0),
        (0x7f4000, 0x0000ff, 255, 255)
    );
}

#[test]
fn contrast_uses_linear_premultiplied_colors_and_exempts_graphics_not_decorations() {
    let mut options = RenderOptions {
        appearance: Appearance {
            minimum_contrast: 7.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut cell = FrameCell {
        text: "A".into(),
        fg: 0x707070,
        bg: 0x808080,
        background_explicit: true,
        width: 1,
        ..Default::default()
    };
    assert_eq!(options.cell_colors(&cell, None, 0), (0, 0x808080, 255, 255));
    cell.text = "█".into();
    assert_eq!(
        options.cell_colors(&cell, None, 0),
        (0x707070, 0x808080, 255, 255)
    );
    assert_eq!(options.decoration_color(&cell, None, 0, None), (0, 255));
    options.appearance.minimum_contrast = 15.0;
    cell.text = "A".into();
    cell.fg = 0x7f7f7f;
    cell.pre_faint_foreground = Some(0xffffff);
    cell.faint = true;
    cell.bg = 0;
    assert_eq!(options.cell_colors(&cell, None, 0), (0xffffff, 0, 255, 255));
}

#[test]
fn native_capture_preserves_display_rgb_and_lossless_appearance_metadata() -> Result<()> {
    let mut session = crate::Session::replay(crate::SessionOptions {
        columns: 3,
        rows: 1,
        ..Default::default()
    })?;
    let background = session.frame()?.background;
    session.feed(
        format!(
            "\x1b[38;2;255;129;3;48;2;{};{};{};2mA\x1b[22;7mB\x1b[27;8mC",
            (background >> 16) & 255,
            (background >> 8) & 255,
            background & 255,
        )
        .as_bytes(),
    )?;
    let frame = session.frame()?;
    let cells = &frame.lines[0].cells;
    assert_eq!(cells[0].fg, 0x7f4001);
    assert_eq!(cells[0].pre_faint_foreground, Some(0xff8103));
    assert!(cells[0].background_explicit);
    assert_eq!(cells[0].bg, background);
    assert_eq!(cells[1].fg, background);
    assert_eq!(cells[1].bg, 0xff8103);
    assert!(cells[1].inverse);
    assert_eq!(cells[2].fg, background);
    assert_eq!(cells[2].pre_faint_foreground, Some(0xff8103));
    assert!(cells[2].invisible);
    let foreground = frame.foreground;
    let mut delta_cursor = crate::FrameDeltaCursor::default();
    let delta = session.frame_delta(&mut delta_cursor)?;
    assert_eq!(delta.metadata.foreground, foreground);
    Ok(())
}

fn render_fixture() -> (RenderOptions, Frame) {
    let options = RenderOptions {
        cell_width: 4,
        cell_height: 4,
        font_size: 4.0,
        baseline: 3.0,
        padding: 0,
        show_cursor: false,
        appearance: Appearance {
            background_opacity: 0.25,
            selection_background: Some(CellColor::CellForeground),
            ..Default::default()
        },
        ..Default::default()
    };
    let frame = Frame {
        columns: 4,
        rows: 1,
        foreground: 0xffffff,
        background: 0x001020,
        lines: vec![FrameRow {
            viewport_y: 0,
            cells: vec![
                FrameCell {
                    text: "█".into(),
                    width: 1,
                    fg: 0x7f0000,
                    pre_faint_foreground: Some(0xff0000),
                    bg: 0x0000ff,
                    background_explicit: true,
                    faint: true,
                    ..Default::default()
                },
                FrameCell {
                    text: " ".into(),
                    width: 1,
                    bg: 0x001020,
                    ..Default::default()
                },
                FrameCell {
                    text: " ".into(),
                    width: 1,
                    bg: 0x336699,
                    background_explicit: true,
                    ..Default::default()
                },
                FrameCell {
                    text: " ".into(),
                    width: 1,
                    fg: 0xaabbcc,
                    bg: 0x001020,
                    selected: true,
                    ..Default::default()
                },
            ],
            ..Default::default()
        }],
        ..Default::default()
    };
    (options, frame)
}

fn pixel(pixels: &[u8], x: usize) -> &[u8] {
    &pixels[x * 4..x * 4 + 4]
}

fn assert_appearance_pixels(pixels: &[u8]) {
    let faint = pixel(pixels, 1);
    assert!(
        faint[0].abs_diff(188) <= 1,
        "linear faint foreground: {faint:?}"
    );
    assert_eq!(faint[1], 0);
    assert!(
        faint[2].abs_diff(187) <= 1,
        "linear faint background: {faint:?}"
    );
    assert_eq!(faint[3], 255);
    assert_eq!(pixel(pixels, 5)[3], 64, "default background opacity");
    assert_eq!(pixel(pixels, 9), [0x33, 0x66, 0x99, 255]);
    assert_eq!(pixel(pixels, 13), [0xaa, 0xbb, 0xcc, 255]);
}

#[cfg(feature = "render-cpu")]
#[test]
fn cpu_pixels_apply_faint_over_color_and_replace_transparent_retained_rows() -> Result<()> {
    let (options, mut frame) = render_fixture();
    let renderer = crate::headless::Renderer::new(options)?;
    let mut target = renderer.target();
    assert_appearance_pixels(target.render_frame(&frame)?.rgba());
    frame.lines[0].cells[0] = FrameCell {
        text: " ".into(),
        width: 1,
        bg: frame.background,
        ..Default::default()
    };
    let pixels = target.render_frame(&frame)?.rgba();
    assert_eq!(pixel(pixels, 1)[3], 64, "old opaque cell must be cleared");
    assert_eq!(pixel(pixels, 1), pixel(pixels, 5));
    Ok(())
}

#[cfg(feature = "render-gpu")]
#[test]
#[ignore = "requires a physical Vulkan GPU"]
fn gpu_pixels_apply_faint_over_color_and_replace_transparent_retained_rows() -> Result<()> {
    let (device, queue) = crate::wgpu_renderer::tests::native_device()?;
    let (options, mut frame) = render_fixture();
    let resources = crate::wgpu_renderer::GpuResources::new(&device, &queue);
    let mut renderer = resources.renderer(options)?;
    let mut readback = crate::wgpu_renderer::Readback::new(&device, 16, 4)?;
    renderer.render(&frame)?;
    let pixels = readback.read(&device, &queue, renderer.native_texture())?;
    assert_appearance_pixels(&pixels);
    frame.lines[0].cells[0] = FrameCell {
        text: " ".into(),
        width: 1,
        bg: frame.background,
        ..Default::default()
    };
    renderer.render(&frame)?;
    let pixels = readback.read(&device, &queue, renderer.native_texture())?;
    assert_eq!(pixel(&pixels, 1)[3], 64, "old opaque cell must be cleared");
    assert_eq!(pixel(&pixels, 1), pixel(&pixels, 5));
    Ok(())
}
