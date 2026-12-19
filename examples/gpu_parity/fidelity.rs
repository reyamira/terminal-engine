use super::{Args, COLUMNS, ROWS, Result, backend::Backend, fixtures, report, save};
use serde::{Deserialize, Serialize};
use std::path::Path;
use terminal_engine::headless::Appearance;

#[derive(Serialize, Deserialize)]
pub struct Proof {
    pub cases: Vec<Case>,
}

#[derive(Serialize, Deserialize)]
pub struct Case {
    text: String,
    mark_changed_pixels: usize,
    component_changed_pixels: Vec<usize>,
    following_cells_unchanged: bool,
    canonical_pixels_identical: bool,
}

impl Proof {
    pub fn valid(&self) -> bool {
        self.cases.iter().all(|case| {
            case.mark_changed_pixels > 0
                && case.following_cells_unchanged
                && case.component_changed_pixels.iter().all(|count| *count > 0)
                && case.canonical_pixels_identical
        })
    }
}

/// Compare marks with their base and canonical equivalent in ordinary text.
/// Visible ink in a larger region cannot prove that a combining mark survived.
pub fn prove(backend: &mut Backend, args: &Args, directory: &Path) -> Result<Proof> {
    let cell = args.cell.unwrap();
    let dimensions = (COLUMNS * cell.0, ROWS * cell.1);
    let mut proof = Proof { cases: Vec::new() };
    // Keep the multi-mark comparison's character coverage identical. A fully
    // precomposed character can legitimately select a different fallback face.
    for (index, (base, marked, canonical, components)) in [
        ("e", "e\u{301}", "é", &["e"][..]),
        (
            "a",
            "a\u{323}\u{302}",
            "a\u{302}\u{323}",
            &["a\u{323}", "a\u{302}"][..],
        ),
    ]
    .into_iter()
    .enumerate()
    {
        backend.detach()?;
        backend.configure(args, Appearance::default())?;
        let mut session = fixtures::session(cell)?;
        let mut capture = |text: &str| -> Result<Vec<u8>> {
            session.feed(format!("\x1b[?2027h\x1b[2;3HA{text}日本Z\x1b[13;3H").as_bytes())?;
            backend.capture(&mut session, cell)
        };
        let plain = capture(base)?;
        let accent = capture(marked)?;
        let canonical = capture(canonical)?;
        let component_changed_pixels = components
            .iter()
            .map(|text| {
                let component = capture(text)?;
                Ok(report::changed(
                    &component,
                    &accent,
                    dimensions.0,
                    report::pixels([3, 1, 4, 2], cell),
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        for (stage, pixels) in [
            ("base", &plain),
            ("marked", &accent),
            ("canonical", &canonical),
        ] {
            save(
                &directory.join(format!("grapheme-{index}-{stage}")),
                pixels,
                dimensions,
            )?;
        }
        proof.cases.push(Case {
            text: marked.into(),
            component_changed_pixels,
            mark_changed_pixels: report::changed(
                &plain,
                &accent,
                dimensions.0,
                report::pixels([3, 1, 4, 2], cell),
            ),
            following_cells_unchanged: report::changed(
                &plain,
                &accent,
                dimensions.0,
                report::pixels([4, 1, 10, 2], cell),
            ) == 0,
            canonical_pixels_identical: accent == canonical,
        });
    }
    Ok(proof)
}
