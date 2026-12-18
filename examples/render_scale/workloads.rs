//! Retained CPU and GPU rendering. VT input, fixture generation, and correctness
//! comparisons are outside timed sections. GPU submission is not GPU completion.
use super::{Result, ViewRenderer, elapsed, median, memory};
use std::{fmt::Write, time::Instant};
use terminal_engine::{Session, SessionOptions, Theme, View};

mod fidelity;
pub use fidelity::fidelity;

struct Pane<R> {
    session: Session,
    view: View,
    renderer: R,
}

fn replay(columns: u32, rows: u32) -> Result<Session> {
    let mut session = Session::replay({
        let mut options: SessionOptions = Default::default();
        options.columns = columns;
        options.rows = rows;
        options.cell_width = 10;
        options.cell_height = 22;
        options.shell_integration = false;
        options
    })?;
    session.set_theme(&Theme {
        foreground: Some(0xd5deef),
        background: Some(0x101827),
        cursor: Some(0x7dd3fc),
        ..Default::default()
    })?;
    Ok(session)
}

fn initial_grid(columns: u32, rows: u32, id: usize) -> Result<String> {
    let mut grid = String::from("\x1b[?25l\x1b[?1049h");
    for row in 1..=rows {
        write!(
            grid,
            "\x1b[{row};1H\x1b[38;2;125;211;252m│ {id:02} {row:03} │\x1b[0m "
        )?;
        let text = "cargo check --release    src/terminal.rs    0101    ";
        let count = (columns - 13) as usize;
        grid.push_str(&text.repeat(count.div_ceil(text.len()))[..count]);
    }
    Ok(grid)
}

#[derive(Debug, Clone, Copy)]
enum Work {
    Scroll,
    Tui,
    Repaint,
}

impl Work {
    fn update(self, step: usize, rows: u32, columns: u32) -> String {
        match self {
            Self::Scroll => {
                format!("\x1b[{rows};1H\r\n\x1b[32m{step:04}\x1b[0m  compiled module {step}  ✓")
            }
            Self::Tui => {
                let previous = step as u32 % (rows - 3) + 2;
                let next = (step as u32 + 1) % (rows - 3) + 2;
                format!(
                    "\x1b[{previous};1H\x1b[0m  idle   \x1b[{next};1H\x1b[48;2;46;77;101m▶ active \x1b[0m\x1b[{rows};1H\x1b[1m{step:04} updates\x1b[0m"
                )
            }
            Self::Repaint => {
                let line = format!("revision {step:03}   │   ");
                let repeated = line.repeat(columns as usize / line.chars().count());
                let mut change = String::with_capacity(rows as usize * (repeated.len() + 12));
                for y in 1..=rows {
                    write!(change, "\x1b[{y};1H{repeated}").unwrap();
                }
                change
            }
        }
    }
}

pub fn scale<R: ViewRenderer>(mut make: impl FnMut(u32, u32) -> Result<R>) -> Result<()> {
    for (columns, rows, count, work, rounds) in [
        (80, 24, 8, Work::Tui, 9),
        (160, 48, 1, Work::Scroll, 64),
        (160, 48, 1, Work::Tui, 17),
        (384, 98, 1, Work::Repaint, 5),
    ] {
        let (width, height) = (columns * 10, rows * 22);
        let mut panes = Vec::with_capacity(count);
        for id in 0..count {
            let mut renderer = make(width, height)?;
            let mut session = replay(columns, rows)?;
            session.feed(initial_grid(columns, rows, id)?.as_bytes())?;
            let mut view = session.view()?;
            renderer.draw_view(&mut view)?;
            let pixels = renderer.read()?;
            if pixels.len() != width as usize * height as usize * 4 {
                return Err("wrong target geometry".into());
            }
            panes.push(Pane {
                session,
                view,
                renderer,
            });
        }
        memory(&format!("{count}x{columns}x{rows}"));
        let mut draws = Vec::with_capacity(rounds);
        let mut totals = Vec::with_capacity(rounds);
        for step in 0..rounds {
            let bytes = work.update(step, rows, columns);
            for pane in &mut panes {
                pane.session.feed(bytes.as_bytes())?;
            }
            let start = Instant::now();
            for pane in &mut panes {
                pane.renderer.draw_view(&mut pane.view)?;
            }
            draws.push(elapsed(start));
            for pane in &mut panes {
                std::hint::black_box(pane.renderer.read()?);
            }
            totals.push(elapsed(start));
        }
        let draw = median(&mut draws);
        let total = median(&mut totals);
        println!(
            "{work:?} {width}x{height} panes={count} rounds={rounds} median_batch_us draw_or_submit={draw} total={total} p95={}",
            totals[(rounds * 95).div_ceil(100) - 1]
        );
        // Compare retained updates with a clean rebuild, including the first
        // and last panes after every other client has used the shared caches.
        let mut clean = make(width, height)?;
        for pane in &mut panes {
            clean.draw_view(&mut pane.view)?;
            let expected = clean.read()?;
            let actual = pane.renderer.read()?;
            if expected != actual {
                let byte = expected
                    .iter()
                    .zip(&actual)
                    .position(|(a, b)| a != b)
                    .unwrap_or(expected.len());
                return Err(format!(
                    "{work:?}: retained and fresh output differ at pixel ({}, {})",
                    byte / 4 % width as usize,
                    byte / 4 / width as usize
                )
                .into());
            }
        }
    }
    Ok(())
}
