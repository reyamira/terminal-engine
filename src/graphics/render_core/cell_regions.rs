//! Presentation-only replacements. Neither the terminal nor its frame is edited.
use super::Source;
use crate::session::cell_anchor::{CellAnchor, Position};
use crate::{Error, ErrorKind, Result, Session};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Ink {
    glyph: u8,
    pub foreground: Option<u32>,
}

impl Ink {
    pub(super) fn text(&self) -> &str {
        std::str::from_utf8(std::slice::from_ref(&self.glyph)).expect("validated ASCII")
    }
}

struct Region {
    id: u32,
    anchor: CellAnchor,
    painted: Position,
    columns: usize,
    changed: Vec<bool>,
    cells: Vec<Ink>,
}

#[derive(Default)]
pub(crate) struct CellRegions {
    regions: Vec<Region>,
    next_id: u32,
    visible: bool,
    // Parse into a spare buffer so a rejected frame cannot partially replace the last one.
    scratch: Vec<Ink>,
}

impl CellRegions {
    pub(crate) fn add(
        &mut self,
        session: &mut Session,
        column: u32,
        row: i32,
        columns: u32,
        rows: u32,
    ) -> Result<u32> {
        let limit = || Error::new(ErrorKind::LimitExceeded, "cell animation limit exceeded");
        // Bound both the animation buffers and the number of tracked grid references.
        let used: usize = self
            .regions
            .iter()
            .map(|r| r.columns * r.changed.len())
            .sum();
        if self.regions.len() >= 32
            || rows > 256
            || columns.checked_mul(rows).ok_or_else(limit)? as usize > 131_072 - used
        {
            return Err(limit());
        }
        let anchor = CellAnchor::new(session, column, row, columns, rows)?;
        self.next_id = self.next_id.checked_add(1).ok_or_else(limit)?;
        self.regions.push(Region {
            id: self.next_id,
            anchor,
            painted: Position::Hidden,
            columns: columns as usize,
            changed: vec![false; rows as usize],
            cells: Vec::new(),
        });
        Ok(self.next_id)
    }

    pub(crate) fn visibility(&mut self, session: &mut Session, id: u32) -> Result<Option<bool>> {
        let Some(region) = self.regions.iter_mut().find(|r| r.id == id) else {
            return Ok(None);
        };
        Ok(match region.anchor.resolve(session)? {
            Position::Visible { .. } => Some(true),
            Position::Hidden => Some(false),
            Position::Expired => None,
        })
    }

    pub(crate) fn set_frame(&mut self, id: u32, lines: &[impl AsRef<str>]) -> Result<()> {
        let region = self
            .regions
            .iter_mut()
            .find(|r| r.id == id)
            .ok_or_else(|| Error::invalid("unknown cell animation"))?;
        if lines.len() != region.changed.len() {
            return Err(Error::invalid("wrong number of animation rows"));
        }
        let next = &mut self.scratch;
        next.clear();
        next.reserve(region.columns * lines.len());
        for line in lines {
            parse_row(line.as_ref(), region.columns, next)?;
        }
        for (y, row) in next.chunks_exact(region.columns).enumerate() {
            let start = y * region.columns;
            region.changed[y] |= region.cells.get(start..start + region.columns) != Some(row);
        }
        std::mem::swap(next, &mut region.cells);
        Ok(())
    }

    pub(crate) fn remove(&mut self, id: u32) -> bool {
        let Some(index) = self.regions.iter().position(|r| r.id == id) else {
            return false;
        };
        let removed = self.regions.remove(index);
        if self.regions.is_empty() {
            self.scratch = Vec::new();
        }
        matches!(removed.painted, Position::Visible { .. }) && !removed.cells.is_empty()
    }

    pub(super) fn update(&mut self, source: &mut Source<'_>, dirty: &mut [bool]) -> Result<()> {
        self.visible = false;
        for region in &mut self.regions {
            let next = match source {
                Source::Session(session) if region.anchor.belongs_to(session) => {
                    region.anchor.resolve(session)?
                }
                _ => Position::Hidden,
            };
            if next == Position::Hidden && region.painted == Position::Hidden {
                continue;
            }
            self.visible |= matches!(next, Position::Visible { .. });
            let moved = region.painted != next;
            for (offset, changed) in region.changed.iter_mut().enumerate() {
                if moved || *changed {
                    for position in [region.painted, next] {
                        if let Position::Visible { row, .. } = position
                            && let Some(flag) = dirty.get_mut((row + offset as i32) as usize)
                        {
                            *flag = true;
                        }
                    }
                    *changed = false;
                }
            }
            region.painted = next;
        }
        self.regions.retain(|r| r.painted != Position::Expired);
        Ok(())
    }

    pub(super) fn at(&self, x: usize, y: u32) -> Option<Ink> {
        if !self.visible {
            return None;
        }
        self.regions.iter().rev().find_map(|region| {
            let Position::Visible { column, row } = region.painted else {
                return None;
            };
            let x = x.checked_sub(column as usize)?;
            let y = (y as i32 - row) as usize;
            if x >= region.columns || y >= region.changed.len() {
                return None;
            }
            region.cells.get(y * region.columns + x).copied()
        })
    }
}

// This is data, not VT input. Accept only printable ASCII and foreground SGR.
fn parse_row(mut text: &str, columns: usize, cells: &mut Vec<Ink>) -> Result<()> {
    let end = cells.len() + columns;
    let mut foreground = None;
    let invalid = || Error::invalid("expected printable ASCII, SGR 38;2;R;G;B, 39 or 0");
    while let Some(&glyph) = text.as_bytes().first() {
        if let Some(sgr) = text.strip_prefix("\x1b[") {
            let (params, rest) = sgr.split_once('m').ok_or_else(invalid)?;
            foreground = match params {
                "0" | "39" => None,
                _ => {
                    let rgb = params.strip_prefix("38;2;").ok_or_else(invalid)?;
                    let mut parts = rgb.split(';');
                    let mut color = 0;
                    for _ in 0..3 {
                        let part = parts.next().ok_or_else(invalid)?;
                        if !part.bytes().all(|b| b.is_ascii_digit()) {
                            return Err(invalid());
                        }
                        color = color << 8 | u32::from(part.parse::<u8>().map_err(|_| invalid())?);
                    }
                    if parts.next().is_some() {
                        return Err(invalid());
                    }
                    Some(color)
                }
            };
            text = rest;
        } else {
            if !(b' '..=b'~').contains(&glyph) {
                return Err(invalid());
            }
            if cells.len() == end {
                return Err(Error::invalid("animation row is too wide"));
            }
            cells.push(Ink { glyph, foreground });
            text = &text[1..];
        }
    }
    if cells.len() != end {
        return Err(Error::invalid("animation row is too short"));
    }
    Ok(())
}
