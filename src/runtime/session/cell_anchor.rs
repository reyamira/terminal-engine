use super::Session;
use crate::{Result, SessionId};
use libghostty_vt::{
    grid_ref::{GridRef, TrackedGridRef},
    point::{Coordinate, Point, Space},
    screen::{CellContentTag, CellWide, cell},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Position {
    Visible { column: u32, row: i32 },
    Hidden,
    Expired,
}

/// A rectangle of printed primary-screen cells, never a text-search result.
///
/// Tracked references follow retained cells through scrolling and reflow. A
/// revision check keeps animation-only ticks free of per-cell native queries.
/// The native API does not report identical writes or transient changes between
/// resolutions; invalidation observes the retained text and rectangle geometry.
pub(crate) struct CellAnchor {
    session: SessionId,
    columns: u32,
    // A pin per row detects splits and merges without adding a native pin per glyph.
    starts: Vec<TrackedGridRef>,
    text: Vec<u8>,
    revision: u64,
    position: Position,
}

impl CellAnchor {
    /// `row` is relative to the primary live grid, not the scrolled viewport.
    /// Negative rows address retained history. Only printed ASCII is accepted;
    /// an erased cell is not a printed space.
    pub(crate) fn new(
        session: &mut Session,
        column: u32,
        row: i32,
        columns: u32,
        rows: u32,
    ) -> Result<Self> {
        session.refresh()?;
        if session.alternate_screen {
            return Err("cell anchors require the primary screen".into());
        }
        if columns == 0 || rows == 0 {
            return Err("cell anchor dimensions must be nonzero".into());
        }
        let right = column
            .checked_add(columns)
            .ok_or("cell anchor column range overflows")?;
        let top = i64::from(session.scrollback_rows) + i64::from(row);
        let bottom = i64::from(row) + i64::from(rows);
        if right > session.columns || top < 0 || bottom > i64::from(session.rows) {
            return Err("cell anchor rectangle is outside the retained primary grid".into());
        }
        let top = u32::try_from(top).map_err(|_| "cell anchor row exceeds native range")?;
        top.checked_add(rows)
            .ok_or("cell anchor row range overflows")?;
        let mut starts = Vec::with_capacity(rows as usize);
        let mut text = Vec::with_capacity(columns as usize * rows as usize);
        for y in top..top + rows {
            starts.push(session.terminal.track_grid_ref(point(session, column, y))?);
            for x in column..right {
                let cell = session.terminal.grid_ref(point(session, x, y))?;
                text.push(
                    printed_ascii(cell)?
                        .ok_or("cell anchors require printed single-width ASCII text")?,
                );
            }
        }
        Ok(Self {
            session: session.id,
            columns,
            starts,
            text,
            revision: session.revision,
            position: viewport_position(session, column, top, rows),
        })
    }

    pub(crate) fn belongs_to(&self, session: &Session) -> bool {
        self.session == session.id
    }

    pub(crate) fn resolve(&mut self, session: &mut Session) -> Result<Position> {
        if !self.belongs_to(session) {
            return Err("cell anchor belongs to a different session".into());
        }
        if self.position == Position::Expired {
            return Ok(Position::Expired);
        }
        if session.pending {
            session.refresh()?;
        }
        if self.revision == session.revision {
            return Ok(self.position);
        }
        if session.alternate_screen {
            self.position = Position::Hidden;
            self.revision = session.revision;
            return Ok(self.position);
        }
        let Some(origin) = self.starts[0].point(Space::Screen)? else {
            return Ok(self.expire());
        };
        if u32::from(origin.x) + self.columns > session.columns {
            return Ok(self.expire());
        }
        let column = u32::from(origin.x);
        let rows = self.starts.len() as u32;
        let next = viewport_position(session, column, origin.y, rows);
        for (offset, start) in self.starts.iter().enumerate() {
            let y = origin.y + offset as u32;
            if offset != 0 && start.point(Space::Screen)? != Some(Coordinate { x: origin.x, y }) {
                return Ok(self.expire());
            }
            // Retained history cannot be edited. Check it when it enters the viewport.
            if next == Position::Hidden && y < session.scrollback_rows {
                continue;
            }
            let base = offset * self.columns as usize;
            for x in 0..self.columns {
                let cell = session.terminal.grid_ref(point(session, column + x, y))?;
                if printed_ascii(cell)? != Some(self.text[base + x as usize]) {
                    return Ok(self.expire());
                }
            }
        }
        self.position = next;
        self.revision = session.revision;
        Ok(self.position)
    }

    fn expire(&mut self) -> Position {
        self.starts.clear();
        self.position = Position::Expired;
        self.position
    }
}

// Avoid traversing the scrollback page list for every live or visible cell.
fn point(session: &Session, column: u32, y: u32) -> Point {
    let x = column as u16; // Validated against the native grid width.
    if let Some(y) = y.checked_sub(session.scrollback_rows) {
        return Point::Active(Coordinate { x, y });
    }
    let top = session.scrollback_rows - session.viewport_offset;
    match y.checked_sub(top) {
        Some(y) if y < session.rows => Point::Viewport(Coordinate { x, y }),
        _ => Point::Screen(Coordinate { x, y }),
    }
}

fn printed_ascii(reference: GridRef<'_>) -> Result<Option<u8>> {
    let (codepoint, content, width) =
        reference
            .cell()?
            .get_multi((cell::Codepoint, cell::ContentTag, cell::Wide))?;
    Ok((content == CellContentTag::Codepoint
        && width == CellWide::Narrow
        && (' '..='~').contains(&codepoint))
    .then_some(codepoint as u8))
}

fn viewport_position(session: &Session, column: u32, screen_row: u32, rows: u32) -> Position {
    let viewport_top = i64::from(session.scrollback_rows) - i64::from(session.viewport_offset);
    let row = i64::from(screen_row) - viewport_top;
    if row + i64::from(rows) <= 0 || row >= i64::from(session.rows) {
        return Position::Hidden;
    }
    Position::Visible {
        column,
        row: row as i32, // Visible rows are bounded by the region and viewport heights.
    }
}

impl Session {
    /// Return the zero-based cursor row in the active grid, independent of scrolling.
    pub fn live_cursor_row(&self) -> Result<u32> {
        self.check_reply()?;
        Ok(u32::from(self.terminal.cursor_y()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ScrollNavigation, SessionOptions};

    fn session(columns: u32, rows: u32) -> Session {
        Session::replay(SessionOptions {
            columns,
            rows,
            ..SessionOptions::default()
        })
        .unwrap()
    }

    fn visible(row: i32) -> Position {
        Position::Visible { column: 0, row }
    }

    #[test]
    fn rejects_invalid_ranges_and_nonprinted_or_nonascii_cells() {
        let mut session = session(12, 3);
        session.feed("A e\u{301}界\r\nASCII".as_bytes()).unwrap();
        for (column, row, columns, rows) in [
            (0, 0, 0, 1),
            (0, 0, 1, 0),
            (u32::MAX, 0, 2, 1),
            (11, 0, 2, 1),
            (0, -1, 1, 1),
            (0, 2, 1, 2),
            (0, i32::MIN, 1, u32::MAX),
            (0, 0, 1, u32::MAX),
            (0, 2, 1, 1),
            (2, 0, 1, 1),
            (3, 0, 1, 1),
            (4, 0, 1, 1),
        ] {
            assert!(CellAnchor::new(&mut session, column, row, columns, rows).is_err());
        }
        assert!(CellAnchor::new(&mut session, 0, 0, 2, 1).is_ok());
        session.feed(b"\x1b[?1049hASCII").unwrap();
        assert!(CellAnchor::new(&mut session, 0, 0, 1, 1).is_err());
    }

    #[test]
    fn scrolling_clips_both_edges_and_keeps_history_identity() {
        let mut session = session(8, 3);
        session.feed(b"old0\r\nold1\r\nAAA\r\nBBB\r\nCCC").unwrap();
        let mut anchor = CellAnchor::new(&mut session, 0, 0, 3, 3).unwrap();
        assert_eq!(anchor.resolve(&mut session).unwrap(), visible(0));
        session
            .scroll(ScrollNavigation::Delta { delta: -1 })
            .unwrap();
        assert_eq!(anchor.resolve(&mut session).unwrap(), visible(1));
        assert_eq!(session.live_cursor_row().unwrap(), 2);
        session.scroll(ScrollNavigation::Bottom).unwrap();
        session.feed(b"\r\nDDD").unwrap();
        assert_eq!(anchor.resolve(&mut session).unwrap(), visible(-1));
        let mut historical = CellAnchor::new(&mut session, 0, -1, 3, 3).unwrap();
        assert_eq!(historical.resolve(&mut session).unwrap(), visible(-1));
        session.feed(b"\r\nEEE\r\nFFF").unwrap();
        assert_eq!(anchor.resolve(&mut session).unwrap(), Position::Hidden);
        session.scroll(ScrollNavigation::Top).unwrap();
        assert_eq!(anchor.resolve(&mut session).unwrap(), visible(2));
    }

    #[test]
    fn alternate_screen_hides_without_rebinding() {
        let mut session = session(8, 3);
        session.feed(b"STATIC").unwrap();
        let mut anchor = CellAnchor::new(&mut session, 0, 0, 6, 1).unwrap();
        session.feed(b"\x1b[?1049hSTATIC").unwrap();
        assert_eq!(anchor.resolve(&mut session).unwrap(), Position::Hidden);
        session.feed(b"\x1b[?1049l").unwrap();
        assert_eq!(anchor.resolve(&mut session).unwrap(), visible(0));
    }

    #[test]
    fn interior_overwrite_expires_permanently_without_searching_duplicates() {
        let mut session = session(8, 3);
        session.feed(b"SAME\r\nSAME").unwrap();
        let mut anchor = CellAnchor::new(&mut session, 0, 0, 4, 1).unwrap();
        session.feed(b"\x1b[1;2HX").unwrap();
        assert_eq!(anchor.resolve(&mut session).unwrap(), Position::Expired);
        session.feed(b"\x1b[1;2HA").unwrap();
        assert_eq!(anchor.resolve(&mut session).unwrap(), Position::Expired);
    }

    #[test]
    fn erasing_printed_spaces_expires() {
        let mut session = session(8, 3);
        session.feed(b"   ").unwrap();
        let mut anchor = CellAnchor::new(&mut session, 0, 0, 3, 1).unwrap();
        session.feed(b"\x1b[1;2H\x1b[X").unwrap();
        assert_eq!(anchor.resolve(&mut session).unwrap(), Position::Expired);
    }

    #[test]
    fn compatible_resize_retains_but_reflowed_rectangle_expires() {
        let mut session = session(8, 4);
        session.feed(b"ABCDEFGH").unwrap();
        let mut anchor = CellAnchor::new(&mut session, 0, 0, 6, 1).unwrap();
        session.resize(10, 4, 8, 16).unwrap();
        assert_eq!(anchor.resolve(&mut session).unwrap(), visible(0));
        session.resize(4, 4, 8, 16).unwrap();
        assert_eq!(anchor.resolve(&mut session).unwrap(), Position::Expired);
    }

    #[test]
    fn eviction_and_grid_reset_expire() {
        for reset in [false, true] {
            let mut session = Session::replay(SessionOptions {
                columns: 8,
                rows: 3,
                scrollback_max_bytes: Some(0),
                ..SessionOptions::default()
            })
            .unwrap();
            session.feed(b"ANCHOR").unwrap();
            let mut anchor = CellAnchor::new(&mut session, 0, 0, 6, 1).unwrap();
            session
                .feed(if reset { b"\x1bc" } else { b"\r\nB\r\nC\r\nD" })
                .unwrap();
            assert_eq!(anchor.resolve(&mut session).unwrap(), Position::Expired);
        }
    }

    #[test]
    fn reflow_keeps_rectangular_content_but_expires_merged_rows() {
        let mut session = session(4, 4);
        session.feed(b"ABCDEFGH").unwrap();
        let mut line = CellAnchor::new(&mut session, 0, 1, 4, 1).unwrap();
        let mut rectangle = CellAnchor::new(&mut session, 0, 0, 4, 2).unwrap();
        session.resize(8, 4, 8, 16).unwrap();
        assert_eq!(
            line.resolve(&mut session).unwrap(),
            Position::Visible { column: 4, row: 0 }
        );
        assert_eq!(rectangle.resolve(&mut session).unwrap(), Position::Expired);
    }

    #[test]
    fn another_session_cannot_resolve_even_a_cached_anchor() {
        let mut first = session(8, 3);
        let mut second = session(8, 3);
        first.feed(b"SAME").unwrap();
        second.feed(b"SAME").unwrap();
        let mut anchor = CellAnchor::new(&mut first, 0, 0, 4, 1).unwrap();
        assert!(anchor.resolve(&mut second).is_err());
        assert_eq!(anchor.resolve(&mut first).unwrap(), visible(0));
    }
}
