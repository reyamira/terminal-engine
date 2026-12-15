use super::{MAX_CACHED_BYTES, MAX_CACHED_RUNS, TextResources};
use std::rc::Rc;

#[test]
fn runs_keep_cell_anchors_ligatures_combining_marks_and_fallback() {
    let mut resources = TextResources::default();
    let run = resources.shape("!=", &[(0, 0), (1, 1), (2, 2)], false, false);
    let joined: Vec<_> = run.glyphs.iter().map(|g| (g.font_id, g.glyph_id)).collect();
    let mut separate = Vec::new();
    for text in ["!", "="] {
        let run = resources.shape(text, &[(0, 0), (1, 1)], false, false);
        separate.extend(run.glyphs.iter().map(|g| (g.font_id, g.glyph_id)));
    }
    assert_ne!(
        joined, separate,
        "the installed primary font must supply programming ligatures"
    );
    let run = resources.shape(
        "Ae\u{301}日本🦀Z",
        &[(0, 0), (1, 1), (4, 2), (7, 4), (10, 6), (14, 8), (15, 9)],
        false,
        false,
    );
    let glyphs = &run.glyphs;
    assert!(
        glyphs
            .iter()
            .any(|glyph| glyph.font_id != glyphs[0].font_id),
        "missing fallback font"
    );
    for (byte, column) in [(0, 0), (1, 1), (4, 2), (7, 4), (10, 6), (14, 8)] {
        let x = glyphs
            .iter()
            .filter(|g| g.start == byte)
            .map(|g| g.x)
            .reduce(f32::min)
            .unwrap();
        assert_eq!(x, column as f32 * 10.0);
    }
}

#[test]
fn rtl_spans_keep_visual_order_and_joining_inside_their_cells() {
    let mut resources = TextResources::default();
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
    let mut resources = TextResources::default();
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
    let text = "x".repeat(4096);
    for number in 0..24 {
        let text = format!("{number:02}{text}");
        let anchors: Vec<_> = (0..=text.len()).map(|byte| (byte, byte)).collect();
        resources.shape(&text, &anchors, false, false);
    }
    assert!(resources.cached_bytes <= MAX_CACHED_BYTES);
}
