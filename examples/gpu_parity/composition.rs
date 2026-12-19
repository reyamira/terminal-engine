use super::{Args, COLUMNS, ROWS, Result, backend::Backend, fixtures, report, save};
use serde::{Deserialize, Serialize};
use std::path::Path;
use terminal_engine::headless::Appearance;

#[derive(Serialize, Deserialize)]
pub struct Proof {
    pub accent_changed_pixels: usize,
    pub following_cells_unchanged: bool,
    pub canonical_pixels_identical: bool,
    pub cases: Vec<Case>,
}

#[derive(Serialize, Deserialize)]
pub struct Case {
    text: String,
    reference: String,
    column: u32,
    reference_column: u32,
    width: u32,
    pixels_identical: bool,
    native_anchor_valid: bool,
}

impl Proof {
    pub fn valid(&self) -> bool {
        self.accent_changed_pixels > 0
            && self.following_cells_unchanged
            && self.canonical_pixels_identical
            && self
                .cases
                .iter()
                .all(|case| case.pixels_identical && case.native_anchor_valid)
    }
}

pub fn prove(backend: &mut Backend, args: &Args, directory: &Path) -> Result<Proof> {
    let cell = args.cell.unwrap();
    let dimensions = (COLUMNS * cell.0, ROWS * cell.1);
    backend.detach()?;
    backend.configure(args, Appearance::default())?;
    let mut session = fixtures::session(cell)?;
    session.set_preedit("ni 日本")?;
    let plain = backend.capture(&mut session, cell)?;
    session.set_preedit("ni\u{301} 日本")?;
    let accent = backend.capture(&mut session, cell)?;
    session.set_preedit("ní 日本")?;
    let canonical = backend.capture(&mut session, cell)?;
    for (name, pixels) in [
        ("plain", &plain),
        ("accent", &accent),
        ("canonical", &canonical),
    ] {
        save(
            &directory.join(format!("composition-{name}")),
            pixels,
            dimensions,
        )?;
    }
    let mut proof = Proof {
        accent_changed_pixels: report::changed(
            &plain,
            &accent,
            dimensions.0,
            report::pixels([3, 12, 4, 13], cell),
        ),
        following_cells_unchanged: report::changed(
            &plain,
            &accent,
            dimensions.0,
            report::pixels([4, 12, 10, 13], cell),
        ) == 0,
        canonical_pixels_identical: accent == canonical,
        cases: Vec::new(),
    };
    // Compare native overlays with ordinary underlined terminal text. This
    // tests glyph content and anchors, not just visible ink or other engines.
    for (index, (text, reference, column, reference_column, width)) in [
        ("ni\u{301} 日本", "ni\u{301} 日本", 2, 2, 7),
        ("a\u{323}\u{302}", "a\u{323}\u{302}", 2, 2, 1),
        ("👩\u{200d}💻", "👩\u{200d}💻", 2, 2, 2),
        ("☝🏻", "☝🏻", 2, 2, 2),
        ("☀\u{fe0f}", "☀\u{fe0f}", 2, 2, 2),
        ("☀\u{fe0e}", "☀\u{fe0e}", 2, 2, 1),
        ("🇯🇵", "🇯🇵", 2, 2, 2),
        ("سلام", "سلام", 2, 2, 4),
        ("日本e\u{301}", "本e\u{301}", 39, 37, 3),
        (
            "long long long long long 日本👩\u{200d}💻",
            "👩\u{200d}💻",
            39,
            38,
            2,
        ),
        ("\u{301}", "", 2, 2, 0),
        ("", "", 2, 2, 0),
    ]
    .into_iter()
    .enumerate()
    {
        backend.detach()?;
        let mut overlay = fixtures::session(cell)?;
        overlay.feed(format!("\x1b[?2027h\x1b[13;{}H", column + 1).as_bytes())?;
        overlay.set_preedit(text)?;
        let pixels = backend.capture(&mut overlay, cell)?;
        let rect = backend
            .native_ime_rect(&mut overlay)?
            .ok_or("native composition lost its candidate anchor")?;
        let anchor_column = if width == 0 {
            column
        } else {
            reference_column + width - 1
        };
        let native_anchor_valid = rect == [anchor_column * cell.0, 12 * cell.1, cell.0, cell.1];
        save(
            &directory.join(format!("composition-{index}-overlay")),
            &pixels,
            dimensions,
        )?;
        backend.detach()?;
        let mut terminal = fixtures::session(cell)?;
        terminal.feed(
            format!(
                "\x1b[?2027h\x1b[13;{}H\x1b[4m{reference}\x1b[0m\x1b[16;40H",
                reference_column + 1,
            )
            .as_bytes(),
        )?;
        let expected = backend.capture(&mut terminal, cell)?;
        save(
            &directory.join(format!("composition-{index}-terminal")),
            &expected,
            dimensions,
        )?;
        proof.cases.push(Case {
            text: text.into(),
            reference: reference.into(),
            column,
            reference_column,
            width,
            pixels_identical: pixels == expected,
            native_anchor_valid,
        });
    }
    Ok(proof)
}
