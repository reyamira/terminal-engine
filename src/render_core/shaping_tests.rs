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
fn arabic_keeps_terminal_cell_order_and_contextual_shaping() {
    let mut resources = resources();
    let run = resources.shape(
        "سلام",
        &[(0, 0), (2, 1), (4, 2), (6, 3), (8, 4)],
        false,
        false,
    );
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
