use super::{MAX_CACHED_BYTES, MAX_CACHED_RUNS, TextResources};
use crate::{ErrorKind, render_core::RenderOptions};
use std::rc::Rc;

fn resources() -> TextResources {
    TextResources::new(&RenderOptions::default()).unwrap()
}

#[test]
fn runs_keep_cell_anchors_combining_marks_and_fallback() {
    let mut ligatures = TextResources::new(&RenderOptions {
        font_family: "FantasqueSansM Nerd Font Mono".into(),
        ..Default::default()
    })
    .unwrap();
    let joined = ligatures.shape("!=", &[(0, 0), (1, 1), (2, 2)], false, false);
    let joined: Vec<_> = joined
        .glyphs
        .iter()
        .map(|glyph| (glyph.font_id, glyph.glyph_id))
        .collect();
    let mut separate = Vec::new();
    for text in ["!", "="] {
        let run = ligatures.shape(text, &[(0, 0), (1, 1)], false, false);
        separate.extend(
            run.glyphs
                .iter()
                .map(|glyph| (glyph.font_id, glyph.glyph_id)),
        );
    }
    assert_ne!(
        joined, separate,
        "the programming font must preserve ligatures"
    );
    let mut resources = resources();
    let run = resources.shape(
        "Ae\u{301}日本🦀Z",
        &[(0, 0), (1, 1), (4, 2), (7, 4), (10, 6), (14, 8), (15, 9)],
        false,
        false,
    );
    assert!(run.glyphs.iter().all(|glyph| glyph.glyph_id != 0));
    assert!(
        run.glyphs
            .iter()
            .any(|glyph| glyph.font_id != run.glyphs[0].font_id),
        "mixed scripts must use the configured database's fallback fonts"
    );
    for (byte, column) in [(0, 0), (1, 1), (4, 2), (7, 4), (10, 6), (14, 8)] {
        let x = run
            .glyphs
            .iter()
            .filter(|g| g.start == byte)
            .map(|g| g.x)
            .reduce(f32::min)
            .unwrap();
        assert_eq!(x, column as f32 * 10.0);
    }
    let run = resources.shape("!=", &[(0, 0), (1, 1), (2, 2)], false, false);
    assert!(!run.glyphs.is_empty());
    // Keep a single shaped run so fonts that support programming ligatures can use them.
    assert!(
        run.glyphs
            .iter()
            .all(|glyph| glyph.x >= 0.0 && glyph.x < 20.0)
    );
}

#[test]
fn unicode_clusters_keep_real_glyphs_and_canonical_accents() {
    let mut resources = resources();
    for text in [
        "日",
        "本",
        "न",
        "क्षि",
        "ก้",
        "👩\u{200d}💻",
        "👍🏽",
        "🇯🇵",
        "1\u{fe0f}\u{20e3}",
        "a\u{323}\u{302}",
    ] {
        let run = resources.shape(text, &[(0, 0), (text.len(), 2)], false, false);
        assert!(!run.glyphs.is_empty(), "{text:?} lost its glyphs");
        assert!(
            run.glyphs.iter().all(|glyph| glyph.glyph_id != 0),
            "{text:?} contains a missing-glyph box"
        );
        if matches!(text, "👩\u{200d}💻" | "👍🏽" | "🇯🇵" | "1\u{fe0f}\u{20e3}") {
            assert_eq!(run.glyphs.len(), 1, "{text:?} lost its emoji ligature");
        }
    }
    let composed = resources.shape("é", &[(0, 0), (2, 1)], false, false);
    let decomposed = resources.shape("e\u{301}", &[(0, 0), (3, 1)], false, false);
    let glyphs = |run: &super::ShapedRun| {
        run.glyphs
            .iter()
            .map(|glyph| (glyph.font_id, glyph.glyph_id, glyph.x, glyph.y, glyph.w))
            .collect::<Vec<_>>()
    };
    assert_eq!(glyphs(&composed), glyphs(&decomposed));
}

#[test]
fn typography_features_and_cell_boundaries_change_real_glyphs() {
    use crate::render_core::{ShapingBoundary, Typography};
    let options = RenderOptions {
        font_family: "FantasqueSansM Nerd Font Mono".into(),
        ..Default::default()
    };
    let anchors = [(0, 0), (1, 1), (2, 2)];
    let ids = |run: Rc<super::ShapedRun>| {
        run.glyphs
            .iter()
            .map(|glyph| (glyph.font_id, glyph.glyph_id))
            .collect::<Vec<_>>()
    };
    let mut joined = TextResources::new(&options).unwrap();
    let joined_ids = ids(joined.shape("!=", &anchors, false, false));
    let mut features = TextResources::new(&RenderOptions {
        typography: Typography {
            features: vec![(*b"calt", 0)],
            ..Default::default()
        },
        ..options.clone()
    })
    .unwrap();
    let feature_ids = ids(features.shape("!=", &anchors, false, false));
    assert_ne!(joined_ids, feature_ids);
    let mut cells = TextResources::new(&RenderOptions {
        typography: Typography {
            shaping_boundary: ShapingBoundary::Cell,
            ..Default::default()
        },
        ..options.clone()
    })
    .unwrap();
    let cell_ids = ids(cells.shape("!=", &anchors, false, false));
    assert_eq!(feature_ids, cell_ids);
    let mut disabled = TextResources::new(&RenderOptions {
        typography: Typography {
            ligatures: false,
            ..Default::default()
        },
        ..options
    })
    .unwrap();
    assert_eq!(cell_ids, ids(disabled.shape("!=", &anchors, false, false)));
    let combining = cells.shape("e\u{301}A", &[(0, 0), (3, 1), (4, 2)], false, false);
    assert!(
        combining
            .glyphs
            .iter()
            .any(|glyph| glyph.start == 0 && glyph.end == 3)
    );
    assert_eq!(
        combining
            .glyphs
            .iter()
            .find(|glyph| glyph.start == 3)
            .unwrap()
            .x,
        10.0
    );
}

#[test]
fn typography_thickening_changes_outline_pixels_not_cell_geometry() {
    use crate::render_core::Typography;
    let mut normal = resources();
    let mut thick = TextResources::new(&RenderOptions {
        typography: Typography {
            thickening: 0.75,
            offset_x: 1.5,
            ..Default::default()
        },
        ..Default::default()
    })
    .unwrap();
    let anchors = [(0, 0), (1, 1)];
    let a = normal.shape("M", &anchors, false, false);
    let b = thick.shape("M", &anchors, false, false);
    assert_eq!(a.glyphs[0].glyph_id, b.glyphs[0].glyph_id);
    assert_eq!(b.glyphs[0].x - a.glyphs[0].x, 1.5);
    // Use the same subpixel key to isolate Swash outline thickening.
    let key = a.glyphs[0].physical((0.0, 16.0), 1.0).cache_key;
    let a = normal
        .swash
        .get_image_uncached(&mut normal.fonts, key)
        .unwrap();
    let b = thick
        .swash
        .get_image_uncached(&mut thick.fonts, key)
        .unwrap();
    assert_eq!(a.content, cosmic_text::SwashContent::Mask);
    assert_eq!(b.content, cosmic_text::SwashContent::Mask);
    assert!(
        b.data.iter().map(|&v| u64::from(v)).sum::<u64>()
            > a.data.iter().map(|&v| u64::from(v)).sum::<u64>()
    );
}

#[test]
fn missing_bold_face_synthesizes_outline() {
    use cosmic_text::{CacheKey, CacheKeyFlags, Weight};
    let mut resources = resources();
    let id = resources
        .fonts
        .db()
        .faces()
        .find(|face| {
            face.weight.0 < 600
                && resources.fonts.db().with_face_data(face.id, |data, index| {
                    swash::FontRef::from_index(data, index as usize).is_some_and(|font| {
                        font.variations()
                            .find_by_tag(u32::from_be_bytes(*b"wght"))
                            .is_none()
                            && font.color_palettes().next().is_none()
                            && font.color_strikes().next().is_none()
                            && font.charmap().map('M') != 0
                    })
                }) == Some(true)
        })
        .expect("a static monochrome font")
        .id;
    let font = resources.fonts.get_font(id, Weight::NORMAL).unwrap();
    let glyph = font.as_swash().charmap().map('M');
    let normal = CacheKey::new(
        id,
        glyph,
        16.0,
        (0.0, 0.0),
        Weight::NORMAL,
        CacheKeyFlags::empty(),
    )
    .0;
    let bold = CacheKey {
        font_weight: Weight::BOLD,
        ..normal
    };
    let normal = resources
        .swash
        .get_image_uncached(&mut resources.fonts, normal)
        .unwrap();
    let bold = resources
        .swash
        .get_image_uncached(&mut resources.fonts, bold)
        .unwrap();
    assert_eq!(normal.content, cosmic_text::SwashContent::Mask);
    assert_eq!(bold.content, cosmic_text::SwashContent::Mask);
    assert!(
        bold.data.iter().map(|&v| u64::from(v)).sum::<u64>()
            > normal.data.iter().map(|&v| u64::from(v)).sum::<u64>()
    );
}

#[test]
fn typography_faces_weights_and_fallback_reach_the_shaper() {
    use crate::render_core::Typography;
    use cosmic_text::{Style, Weight, fontdb};
    let options = RenderOptions {
        typography: Typography {
            normal_weight: 300,
            bold_weight: 900,
            bold_family: Some("serif".into()),
            italic_family: Some("sans-serif".into()),
            bold_italic_family: Some("serif".into()),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut selected = TextResources::new(&options).unwrap();
    for (bold, italic, family) in [
        (false, false, fontdb::Family::Monospace),
        (true, false, fontdb::Family::Serif),
        (false, true, fontdb::Family::SansSerif),
        (true, true, fontdb::Family::Serif),
    ] {
        let expected = selected
            .fonts
            .db()
            .query(&fontdb::Query {
                families: &[family],
                weight: Weight(if bold { 900 } else { 300 }),
                style: if italic { Style::Italic } else { Style::Normal },
                ..Default::default()
            })
            .unwrap();
        let run = selected.shape("M", &[(0, 0), (1, 1)], bold, italic);
        assert_eq!(run.glyphs[0].font_id, expected);
        assert_eq!(
            run.glyphs[0]
                .physical((0.0, 16.0), 1.0)
                .cache_key
                .font_weight,
            Weight(if bold { 900 } else { 300 }),
        );
    }
    let mut automatic = resources();
    let crab = automatic.shape("🦀", &[(0, 0), (4, 2)], false, false);
    let fallback = automatic
        .fonts
        .db()
        .face(crab.glyphs[0].font_id)
        .unwrap()
        .families[0]
        .0
        .clone();
    let options = RenderOptions {
        typography: Typography {
            system_fallback: false,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut blocked = TextResources::new(&options).unwrap();
    assert!(
        blocked
            .shape("🦀", &[(0, 0), (4, 2)], false, false)
            .glyphs
            .iter()
            .all(|glyph| glyph.glyph_id == 0)
    );
    let mut configured = TextResources::new(&RenderOptions {
        typography: Typography {
            fallback_families: vec![fallback],
            ..options.typography.clone()
        },
        ..options
    })
    .unwrap();
    assert!(
        configured
            .shape("🦀", &[(0, 0), (4, 2)], false, false)
            .glyphs
            .iter()
            .all(|glyph| glyph.glyph_id != 0)
    );
}

#[test]
fn typography_emoji_preference_changes_real_raster_content() {
    use crate::render_core::{EmojiPresentation, Typography};
    let mut text = TextResources::new(&RenderOptions {
        typography: Typography {
            emoji_presentation: EmojiPresentation::Text,
            ..Default::default()
        },
        ..Default::default()
    })
    .unwrap();
    let mut emoji = TextResources::new(&RenderOptions {
        typography: Typography {
            emoji_presentation: EmojiPresentation::Emoji,
            ..Default::default()
        },
        ..Default::default()
    })
    .unwrap();
    let anchors = [(0, 0), (3, 1)];
    let plain = text.shape("❤", &anchors, false, false);
    let color = emoji.shape("❤", &anchors, false, false);
    let a = text
        .swash
        .get_image_uncached(
            &mut text.fonts,
            plain.glyphs[0].physical((0.0, 16.0), 1.0).cache_key,
        )
        .unwrap();
    let b = emoji
        .swash
        .get_image_uncached(
            &mut emoji.fonts,
            color.glyphs[0].physical((0.0, 16.0), 1.0).cache_key,
        )
        .unwrap();
    assert_eq!(a.content, cosmic_text::SwashContent::Mask);
    assert_eq!(b.content, cosmic_text::SwashContent::Color);
    let a = text.shape("1", &[(0, 0), (1, 1)], false, false);
    let b = emoji.shape("1", &[(0, 0), (1, 1)], false, false);
    assert_eq!(a.glyphs[0].font_id, b.glyphs[0].font_id);
    // Explicit variation selectors override both Auto and the configured policy.
    for preference in [
        EmojiPresentation::Auto,
        EmojiPresentation::Text,
        EmojiPresentation::Emoji,
    ] {
        let mut resources = TextResources::new(&RenderOptions {
            typography: Typography {
                emoji_presentation: preference,
                ..Default::default()
            },
            ..Default::default()
        })
        .unwrap();
        for (cell, expected) in [
            ("❤\u{fe0e}", cosmic_text::SwashContent::Mask),
            ("❤\u{fe0f}", cosmic_text::SwashContent::Color),
        ] {
            let run = resources.shape(cell, &[(0, 0), (cell.len(), 2)], false, false);
            let image = resources
                .swash
                .get_image_uncached(
                    &mut resources.fonts,
                    run.glyphs[0].physical((0.0, 16.0), 1.0).cache_key,
                )
                .unwrap();
            assert_eq!(image.content, expected, "{preference:?}: {cell:?}");
        }
    }
}

#[cfg(feature = "render-cpu")]
#[test]
fn typography_cpu_pixels_follow_baseline_offset_and_cell_spacing() {
    use crate::{Session, SessionOptions, headless::Renderer, render_core::Typography};
    let mut session = Session::replay(SessionOptions {
        columns: 2,
        rows: 1,
        shell_integration: false,
        ..Default::default()
    })
    .unwrap();
    session.feed(b"\x1b[40;97mMM\x1b[?25l").unwrap();
    let options = RenderOptions {
        cell_width: 20,
        cell_height: 32,
        baseline: 24.0,
        padding: 0,
        show_cursor: false,
        ..Default::default()
    };
    let original = Renderer::new(options.clone())
        .unwrap()
        .render_session(&mut session)
        .unwrap();
    let moved = Renderer::new(RenderOptions {
        baseline: 25.0,
        typography: Typography {
            offset_x: 2.0,
            ..Default::default()
        },
        ..options.clone()
    })
    .unwrap()
    .render_session(&mut session)
    .unwrap();
    let spaced = Renderer::new(RenderOptions {
        cell_width: 26,
        cell_height: 36,
        ..options
    })
    .unwrap()
    .render_session(&mut session)
    .unwrap();
    let pixel = |image: &crate::headless::Screenshot, x: u32, y: u32| {
        let index = ((y * image.width() + x) * 4) as usize;
        <[u8; 4]>::try_from(&image.rgba()[index..index + 4]).unwrap()
    };
    assert!(
        original
            .rgba()
            .chunks_exact(4)
            .any(|pixel| pixel[..3] != [0, 0, 0])
    );
    for cell in 0..2 {
        for y in 0..31 {
            for x in 0..18 {
                let expected = pixel(&original, cell * 20 + x, y);
                assert_eq!(pixel(&moved, cell * 20 + x + 2, y + 1), expected);
                assert_eq!(pixel(&spaced, cell * 26 + x, y), expected);
            }
        }
    }
    assert_eq!((spaced.width(), spaced.height()), (52, 36));
}

#[test]
fn arabic_keeps_terminal_cell_order_and_contextual_shaping() {
    let mut resources = resources();
    let run = resources.shape(
        "سلام",
        &[(0, 0), (2, 1), (4, 2), (6, 3), (8, 4)],
        false,
        false,
    );
    assert!(run.glyphs.iter().all(|glyph| glyph.glyph_id != 0));
    for (byte, column) in [(0, 0), (2, 1), (4, 2), (6, 3)] {
        let glyph = run.glyphs.iter().find(|glyph| glyph.start == byte).unwrap();
        assert_eq!(glyph.x, column as f32 * 10.0);
        assert!(!glyph.level.is_rtl());
    }
    let mut isolated = Vec::new();
    for text in ["س", "ل", "ا", "م"] {
        isolated.extend(
            resources
                .shape(text, &[(0, 0), (2, 1)], false, false)
                .glyphs
                .iter()
                .map(|glyph| (glyph.font_id, glyph.glyph_id)),
        );
    }
    let joined: Vec<_> = run
        .glyphs
        .iter()
        .map(|glyph| (glyph.font_id, glyph.glyph_id))
        .collect();
    assert_ne!(joined, isolated, "forced LTR must still use Arabic shaping");
}

#[test]
fn cache_eviction_keeps_visible_runs_and_respects_anchor_geometry() {
    let mut resources = resources();
    let anchors = [(0, 0), (1, 1), (2, 2)];
    let held = resources.shape("AB", &anchors, false, false);
    assert!(Rc::ptr_eq(
        &held,
        &resources.shape("AB", &anchors, false, false)
    ));
    let wide = resources.shape("AB", &[(0, 0), (1, 2), (2, 3)], false, false);
    assert!(!Rc::ptr_eq(&held, &wide));
    assert_eq!(wide.glyphs[1].x, 20.0);
    for number in 0..MAX_CACHED_RUNS {
        let text = format!("log {number:05}");
        let anchors: Vec<_> = (0..=text.len()).map(|byte| (byte, byte)).collect();
        resources.shape(&text, &anchors, false, false);
    }
    assert!(resources.recent.len() <= MAX_CACHED_RUNS);
    assert!(resources.cached_bytes <= MAX_CACHED_BYTES);
    assert!(!Rc::ptr_eq(
        &held,
        &resources.shape("AB", &anchors, false, false)
    ));
    assert_eq!(held.glyphs[1].x, 10.0);
    // A small cache reaches the byte limit with a small input, not megabytes of shaping.
    let mut bounded = TextResources::new(&RenderOptions {
        max_svg_bytes: 4096,
        ..Default::default()
    })
    .unwrap();
    let held = bounded.shape("AB", &anchors, false, false);
    for number in 0..32 {
        let text = format!("{number:04}");
        bounded.shape(
            &text,
            &[(0, 0), (1, 1), (2, 2), (3, 3), (4, 4)],
            false,
            false,
        );
    }
    assert!(bounded.cached_bytes <= 4096);
    assert!(!Rc::ptr_eq(
        &held,
        &bounded.shape("AB", &anchors, false, false)
    ));
}

#[test]
fn supplied_fonts_work_without_system_fonts_and_missing_family_falls_back() {
    let loaded = resources();
    let path = loaded
        .fonts
        .db()
        .faces()
        .find_map(|face| match &face.source {
            cosmic_text::fontdb::Source::File(path) => Some(path.clone()),
            cosmic_text::fontdb::Source::SharedFile(path, _) => Some(path.clone()),
            _ => None,
        })
        .expect("a system font file");
    let options = RenderOptions {
        load_system_fonts: false,
        font_files: vec![path],
        font_family: "missing-renderer-test-family".into(),
        cell_width: 13,
        font_size: 19.0,
        cell_height: 27,
        baseline: 21.0,
        ..Default::default()
    };
    let mut isolated = TextResources::new(&options).unwrap();
    let run = isolated.shape("AB", &[(0, 0), (1, 1), (2, 2)], false, false);
    assert_eq!(run.glyphs[1].x, 13.0);
    assert!(run.glyphs.iter().all(|glyph| glyph.font_size == 19.0));
    let empty = RenderOptions {
        load_system_fonts: false,
        ..Default::default()
    };
    assert_eq!(
        TextResources::new(&empty).err().unwrap().kind(),
        ErrorKind::InvalidInput
    );
}

#[cfg(feature = "render-gpu")]
#[test]
fn raster_reset_rebuilds_custom_ids_without_changing_glyph_pixels() {
    let mut resources = resources();
    let anchors = [(0, 0), (1, 1), (2, 2)];
    let old = resources.shape("AB", &anchors, false, false);
    resources.prepare_custom(&old).unwrap();
    let pixels: Vec<_> = resources
        .rasters
        .iter()
        .map(|raster| raster.data.clone())
        .collect();
    assert!(!pixels.is_empty());
    let epoch = resources.raster_epoch();
    resources.trim_caches();
    assert_ne!(resources.raster_epoch(), epoch);
    assert_eq!(resources.cache_bytes(), 0);
    let rebuilt = resources.shape("AB", &anchors, false, false);
    assert!(!Rc::ptr_eq(&old, &rebuilt));
    resources.prepare_custom(&rebuilt).unwrap();
    assert_eq!(rebuilt.custom.get().unwrap().len(), pixels.len());
    for (glyph, expected) in rebuilt.custom.get().unwrap().iter().zip(pixels) {
        assert_eq!(resources.rasters[glyph.id as usize].data, expected);
    }
}

#[cfg(feature = "render-gpu")]
#[test]
fn large_live_glyph_sets_trim_only_after_runs_become_unused() {
    let mut resources = resources();
    let visible = resources.shape("AB", &[(0, 0), (1, 1), (2, 2)], false, false);
    resources.prepare_custom(&visible).unwrap();
    assert!(resources.raster_bytes > 0);
    // Scale the byte budget to this font instead of allocating a large atlas.
    resources.options.max_svg_bytes = resources.raster_bytes * 2;
    assert!(!resources.cache_needs_trim());
    assert!(!resources.cache_needs_trim());
    drop(visible);
    assert!(resources.cache_needs_trim());
}

#[cfg(feature = "render-gpu")]
#[test]
fn failed_raster_preparation_requests_reset_even_with_retained_runs() {
    let mut resources = resources();
    let visible = resources.shape("A", &[(0, 0), (1, 1)], false, false);
    resources.prepare_custom(&visible).unwrap();
    resources.options.max_svg_bytes = resources.raster_bytes;
    let next = resources.shape("Z", &[(0, 0), (1, 1)], false, false);
    assert_eq!(
        resources.prepare_custom(&next).unwrap_err().kind(),
        ErrorKind::LimitExceeded
    );
    assert!(resources.cache_needs_trim());
    resources.trim_caches();
    resources.options.max_svg_bytes = MAX_CACHED_BYTES;
    let recovered = resources.shape("Z", &[(0, 0), (1, 1)], false, false);
    resources.prepare_custom(&recovered).unwrap();
    assert!(!recovered.custom.get().unwrap().is_empty());
}
