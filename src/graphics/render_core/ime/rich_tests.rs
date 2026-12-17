use super::*;
use crate::{Cursor, ErrorKind, FrameRow};

fn options() -> RenderOptions {
    RenderOptions {
        cell_width: 10,
        cell_height: 20,
        baseline: 15.0,
        padding: 3,
        show_cursor: false,
        ..Default::default()
    }
}

fn frame(columns: u32, column: u32) -> Frame {
    Frame {
        columns,
        rows: 1,
        foreground: 0xffffff,
        background: 0x102030,
        cursor: Cursor {
            column,
            ..Default::default()
        },
        preedit: "native".into(),
        ..Default::default()
    }
}

#[test]
fn rich_ranges_reject_split_graphemes_overlap_and_overbudget_without_replacing_input() {
    let options = options();
    let mut ime = ImeState::default();
    let valid = ImeComposition {
        text: "e\u{301}界".into(),
        caret: Some(3),
        ..Default::default()
    };
    ime.set_composition(Some(valid.clone()), &options).unwrap();
    let cases = [
        ImeComposition {
            caret: Some(1),
            ..valid.clone()
        },
        ImeComposition {
            selection: Some(0..2),
            ..valid.clone()
        },
        ImeComposition {
            selection: Some(6..3),
            ..valid.clone()
        },
        ImeComposition {
            attributes: vec![ImeAttribute {
                range: 0..1,
                style: Default::default(),
            }],
            ..valid.clone()
        },
        ImeComposition {
            attributes: vec![
                ImeAttribute {
                    range: 0..6,
                    style: Default::default(),
                },
                ImeAttribute {
                    range: 3..6,
                    style: Default::default(),
                },
            ],
            ..valid.clone()
        },
        ImeComposition {
            text: "a\nb".into(),
            ..Default::default()
        },
    ];
    for invalid in cases {
        assert_eq!(
            ime.set_composition(Some(invalid), &options)
                .unwrap_err()
                .kind(),
            ErrorKind::InvalidInput
        );
        assert_eq!(ime.composition.as_ref(), Some(&valid));
    }
    let limited = RenderOptions {
        max_svg_bytes: 128,
        ..options
    };
    assert_eq!(
        ime.set_composition(Some(valid.clone()), &limited)
            .unwrap_err()
            .kind(),
        ErrorKind::LimitExceeded
    );
    assert_eq!(ime.composition.as_ref(), Some(&valid));
}

#[test]
fn rich_layout_keeps_wide_combining_selection_and_caret_geometry_together() {
    let options = options();
    let mut ime = ImeState::default();
    ime.set_composition(
        Some(ImeComposition {
            text: "e\u{301}界x".into(),
            attributes: vec![ImeAttribute {
                range: 3..6,
                style: ImeStyle {
                    foreground: Some(0xff0088),
                    background: Some(0x112233),
                    underline: ImeUnderline::Double,
                    bold: true,
                    italic: true,
                    ..Default::default()
                },
            }],
            selection: Some(3..6),
            caret: Some(6),
        }),
        &options,
    )
    .unwrap();
    ime.update(&frame(6, 5), &mut [false], &options).unwrap();
    let cells: Vec<_> = ime.cells(&[], 6, 0).collect();
    assert_eq!(
        cells
            .iter()
            .map(|(x, c)| (*x, c.text.as_str(), c.width))
            .collect::<Vec<_>>(),
        [(2, "e\u{301}", 1), (3, "界", 2), (4, "", 0), (5, "x", 1)]
    );
    assert!(cells[1].1.bold && cells[1].1.italic && cells[1].1.selected);
    assert!(cells[2].1.selected);
    assert_eq!(cells[1].1.underline, "double");
    assert_eq!(cells[1].1.fg, 0xff0088);
    assert_eq!(ime.rect(&options).unwrap().x, 53);
    let mut row = Row::default();
    ime.paint_caret(&mut row, 0, &options, &mut 0).unwrap();
    assert_eq!(row.decorations[0].x, 50.0);
    assert_eq!(row.decorations[0].height, 20.0);
}

#[test]
fn composition_widths_follow_variation_selectors_and_long_graphemes() {
    let options = options();
    for (text, width) in [
        ("❤\u{fe0e}".to_owned(), 1),
        ("❤\u{fe0f}".to_owned(), 2),
        ("👩\u{200d}💻".to_owned(), 2),
        (format!("❤\u{fe0f}{}", "\u{301}".repeat(32)), 2),
    ] {
        let mut ime = ImeState::default();
        ime.set_composition(
            Some(ImeComposition {
                text: text.clone(),
                caret: Some(text.len()),
                ..Default::default()
            }),
            &options,
        )
        .unwrap();
        ime.update(&frame(8, 0), &mut [false], &options).unwrap();
        let cells: Vec<_> = ime.cells(&[], 8, 0).collect();
        assert_eq!(cells[0].1.width, width, "{text:?}");
        assert_eq!(cells.len(), usize::from(width), "{text:?}");
        assert_eq!(ime.rect(&options).unwrap().x, 3 + u32::from(width) * 10);
    }
}

#[test]
fn rich_clipping_scrolls_to_caret_and_never_loses_a_fitting_prefix() {
    let options = options();
    let mut ime = ImeState::default();
    for (text, caret, expected) in [
        ("abcd", 4, "abcd"),
        ("abcdef", 0, "abcd"),
        ("abcdef", 6, "def"),
        ("界界界", 9, "界"),
    ] {
        ime.set_composition(
            Some(ImeComposition {
                text: text.into(),
                caret: Some(caret),
                ..Default::default()
            }),
            &options,
        )
        .unwrap();
        ime.update(&frame(4, 0), &mut [false], &options).unwrap();
        assert_eq!(
            ime.cells(&[], 4, 0)
                .map(|(_, c)| c.text.as_str())
                .collect::<String>(),
            expected
        );
        assert!(ime.rect(&options).unwrap().x < 43);
    }
}

#[cfg(feature = "render-cpu")]
#[test]
fn rich_cpu_output_uses_terminal_typography_decorations_and_selection_then_cancels() {
    let options = options();
    let renderer = crate::headless::Renderer::new(options.clone()).unwrap();
    let mut target = renderer.target();
    let frame = frame(8, 0);
    for underline in [
        ImeUnderline::None,
        ImeUnderline::Single,
        ImeUnderline::Double,
        ImeUnderline::Curly,
        ImeUnderline::Dotted,
        ImeUnderline::Dashed,
    ] {
        let style = ImeStyle {
            foreground: Some(0xffaa33),
            background: Some(0x223344),
            underline,
            underline_color: Some(0x33ff88),
            bold: true,
            italic: true,
            overline: true,
            strikethrough: true,
        };
        target
            .set_composition(Some(ImeComposition {
                text: "e\u{301}界".into(),
                attributes: vec![ImeAttribute { range: 0..6, style }],
                selection: Some(3..6),
                caret: None,
            }))
            .unwrap();
        let mut expected = frame.clone();
        expected.preedit.clear();
        let cell = |text: &str, width, selected| FrameCell {
            text: text.into(),
            width,
            fg: style.foreground.unwrap(),
            bg: style.background.unwrap(),
            background_explicit: true,
            bold: true,
            italic: true,
            underline: underline.name(),
            underline_color: style.underline_color,
            overline: true,
            strikethrough: true,
            selected,
            ..Default::default()
        };
        expected.lines.push(FrameRow {
            viewport_y: 0,
            cells: vec![
                cell("e\u{301}", 1, false),
                cell("界", 2, true),
                cell("", 0, true),
            ],
            ..Default::default()
        });
        let expected = renderer.render_frame(&expected).unwrap();
        assert_eq!(
            target.render_frame(&frame).unwrap().rgba(),
            expected.rgba(),
            "{underline:?}"
        );
    }
    target.cancel_composition();
    let mut clear = frame.clone();
    clear.preedit.clear();
    assert_eq!(
        target.render_frame(&frame).unwrap().rgba(),
        renderer.render_frame(&clear).unwrap().rgba()
    );
    target.set_composition(None).unwrap();
    assert_eq!(
        target.render_frame(&frame).unwrap().rgba(),
        renderer.render_frame(&frame).unwrap().rgba()
    );
}

#[cfg(feature = "render-gpu")]
#[test]
fn rich_shared_scene_supplies_gpu_the_same_font_rasters_as_cpu() {
    use std::{cell::RefCell, rc::Rc};
    let options = RenderOptions {
        typography: super::super::Typography {
            thickening: 0.5,
            offset_x: 0.5,
            ..Default::default()
        },
        ..options()
    };
    let resources = Rc::new(RefCell::new(
        super::super::TextResources::new(&options).unwrap(),
    ));
    let mut scene = Scene::new(resources.clone(), options.clone());
    scene
        .ime
        .set_composition(
            Some(ImeComposition {
                text: "e\u{301}界".into(),
                attributes: vec![ImeAttribute {
                    range: 0..6,
                    style: ImeStyle {
                        bold: true,
                        italic: true,
                        ..Default::default()
                    },
                }],
                ..Default::default()
            }),
            &options,
        )
        .unwrap();
    scene
        .update(super::super::Source::Frame(&frame(8, 0)))
        .unwrap();
    let mut resources = resources.borrow_mut();
    for text in &scene.rows[0].text {
        resources.prepare_custom(&text.buffer).unwrap();
        let mut custom = text.buffer.custom.get().unwrap().iter();
        for glyph in &text.buffer.glyphs {
            let physical = glyph.physical((0.0, options.baseline), 1.0);
            let super::super::TextResources { fonts, swash, .. } = &mut *resources;
            let Some(image) = swash.get_image_uncached(fonts, physical.cache_key) else {
                continue;
            };
            if image.placement.width == 0 || image.placement.height == 0 {
                continue;
            }
            let custom = custom.next().unwrap();
            assert_eq!(resources.rasters[custom.id as usize].data, image.data);
            assert_eq!(custom.left, (physical.x + image.placement.left) as f32);
            assert_eq!(custom.top, (physical.y - image.placement.top) as f32);
        }
        assert!(custom.next().is_none());
    }
}
