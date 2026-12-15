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
fn rtl_spans_keep_visual_order_and_joining_inside_their_cells() {
    let mut resources = resources();
    let run = resources.shape(
        "AسلامB",
        &[(0, 0), (1, 1), (3, 2), (5, 3), (7, 4), (9, 5), (10, 6)],
        false,
        false,
    );
    let glyphs = &run.glyphs;
    assert_eq!(glyphs.iter().find(|glyph| glyph.start == 0).unwrap().x, 0.0);
    assert_eq!(
        glyphs.iter().find(|glyph| glyph.start == 9).unwrap().x,
        50.0
    );
    let mut arabic: Vec<_> = glyphs.iter().filter(|glyph| glyph.level.is_rtl()).collect();
    arabic.sort_by_key(|glyph| glyph.start);
    assert!(arabic.len() >= 3);
    assert!(arabic.windows(2).all(|pair| pair[0].x > pair[1].x));
    let right = arabic
        .iter()
        .map(|glyph| glyph.x + glyph.w)
        .reduce(f32::max)
        .unwrap();
    assert_eq!(right, 50.0);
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
