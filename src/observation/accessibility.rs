//! Screen-reader content and semantic navigation over native terminal cells.
//!
//! Snapshots contain visible text, not an input transcript. OSC 133 cell metadata
//! supplies prompt, command, and output regions; no prompt-shaped text is guessed.
//! Positions belong to one observer and revision. Selection rejects stale or
//! foreign positions before changing the native terminal.
//!
//! [`AccessKitTree`] emits AccessKit updates for a host platform adapter. The
//! host owns its window, adapter, focus, and action queue; this module needs none.

mod capture;
mod tree;

pub use accesskit;
pub use tree::{AccessKitSelection, AccessKitTree};

use crate::{Error, ErrorKind, Result, Session, SessionId, View};
use libghostty_vt::point::Coordinate;
use std::ops::Range;

/// A cell in the full active screen, including retained history.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct CellPoint {
    pub row: u32,
    pub column: u16,
}

/// Byte position at a terminal grapheme boundary in one snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccessibilityPosition {
    source: SessionId,
    revision: u64,
    first_row: u32,
    offset: usize,
}

impl AccessibilityPosition {
    pub fn byte_offset(self) -> usize {
        self.offset
    }
    pub fn revision(self) -> u64 {
        self.revision
    }
}

/// Native OSC 133 semantics. Unmarked content uses the native output category.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegionKind {
    Prompt,
    Command,
    Output,
}

impl RegionKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Prompt => "Prompt",
            Self::Command => "Command",
            Self::Output => "Output",
        }
    }
}

/// A contiguous semantic span. Ranges index [`AccessibilitySnapshot::text`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SemanticRegion {
    pub kind: RegionKind,
    pub range: Range<usize>,
}

/// A logical line joins all available soft-wrapped physical rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogicalLine {
    pub range: Range<usize>,
    pub first_row: u32,
    pub last_row: u32,
    /// The requested page starts in the middle of this logical line.
    pub continues_before: bool,
    /// The requested page ends in the middle of this logical line.
    pub continues_after: bool,
}

/// A terminal grapheme, gap space, or hard line break. Wide spacers are omitted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextCell {
    pub range: Range<usize>,
    pub point: CellPoint,
    /// Zero for a hard line break; otherwise the terminal cell width.
    pub width: u8,
    pub kind: RegionKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccessibleCursor {
    pub point: CellPoint,
    pub position: Option<AccessibilityPosition>,
    pub visible: bool,
    pub pending_wrap: bool,
}

/// Inclusive native endpoints, preserving direction and rectangular selection.
/// Text includes the entire selection, even when it extends outside this page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccessibleSelection {
    pub anchor: CellPoint,
    pub focus: CellPoint,
    pub rectangle: bool,
    pub text: String,
}

/// A bounded page of the active native screen. Capture only when accessibility
/// is active, and reuse the snapshot until its observer revision changes.
#[derive(Clone, Debug)]
pub struct AccessibilitySnapshot {
    pub source: SessionId,
    pub revision: u64,
    pub columns: u16,
    pub total_rows: u32,
    pub first_row: u32,
    pub row_count: u32,
    pub alternate_screen: bool,
    pub text: String,
    pub cursor: AccessibleCursor,
    pub selection: Option<AccessibleSelection>,
    pub lines: Vec<LogicalLine>,
    pub regions: Vec<SemanticRegion>,
    pub cells: Vec<TextCell>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavigationUnit {
    Grapheme,
    LogicalLine,
    Region(RegionKind),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Previous,
    Next,
}

impl AccessibilitySnapshot {
    /// Capture the session viewport without rendering images or a visual frame.
    pub fn from_session(session: &Session) -> Result<Self> {
        session.with_terminal(|terminal| {
            capture::read(terminal, session.id(), session.revision(), None)
        })
    }

    /// Capture this observer's independent viewport and native selection.
    pub fn from_view(view: &View) -> Result<Self> {
        view.with_terminal(|terminal| capture::read(terminal, view.id(), view.revision(), None))
    }

    /// Read an explicit page in full-screen coordinates, without scrolling.
    /// The final page is clipped to retained content; zero rows is invalid.
    pub fn session_rows(session: &Session, first_row: u32, rows: u32) -> Result<Self> {
        session.with_terminal(|terminal| {
            capture::read(
                terminal,
                session.id(),
                session.revision(),
                Some((first_row, rows)),
            )
        })
    }

    pub fn view_rows(view: &View, first_row: u32, rows: u32) -> Result<Self> {
        view.with_terminal(|terminal| {
            capture::read(
                terminal,
                view.id(),
                view.revision(),
                Some((first_row, rows)),
            )
        })
    }

    /// Reject offsets inside UTF-8 scalars or terminal grapheme clusters.
    pub fn position(&self, byte_offset: usize) -> Result<AccessibilityPosition> {
        if byte_offset != self.text.len()
            && !self
                .cells
                .iter()
                .any(|cell| cell.range.start == byte_offset)
        {
            return Err(Error::invalid(
                "position is not a terminal grapheme boundary",
            ));
        }
        Ok(AccessibilityPosition {
            source: self.source,
            revision: self.revision,
            first_row: self.first_row,
            offset: byte_offset,
        })
    }

    pub fn cell_position(&self, point: CellPoint) -> Option<AccessibilityPosition> {
        self.cells
            .iter()
            .find(|cell| {
                cell.point.row == point.row
                    && point.column >= cell.point.column
                    && u32::from(point.column)
                        < u32::from(cell.point.column) + u32::from(cell.width.max(1))
            })
            .map(|cell| AccessibilityPosition {
                source: self.source,
                revision: self.revision,
                first_row: self.first_row,
                offset: cell.range.start,
            })
    }

    fn check_position(&self, position: AccessibilityPosition) -> Result<usize> {
        if position.source != self.source
            || position.revision != self.revision
            || position.first_row != self.first_row
        {
            return Err(Error::new(
                ErrorKind::Rejected,
                "stale or foreign accessibility position",
            ));
        }
        self.position(position.offset)?;
        Ok(position.offset)
    }

    /// Strict movement; reaching the page edge returns `None`, never wraps.
    /// Use `first_row`, `row_count`, and `total_rows` to request adjacent pages.
    pub fn navigate(
        &self,
        from: AccessibilityPosition,
        unit: NavigationUnit,
        direction: Direction,
    ) -> Result<Option<AccessibilityPosition>> {
        let offset = self.check_position(from)?;
        let choose = |starts: &mut dyn Iterator<Item = usize>| {
            let mut previous = None;
            for start in starts {
                match direction {
                    Direction::Next if start > offset => return Some(start),
                    Direction::Previous if start < offset => previous = Some(start),
                    _ => {}
                }
            }
            previous
        };
        let next = match unit {
            NavigationUnit::Grapheme => choose(
                &mut self
                    .cells
                    .iter()
                    .map(|cell| cell.range.start)
                    .chain(std::iter::once(self.text.len())),
            ),
            NavigationUnit::LogicalLine => {
                choose(&mut self.lines.iter().map(|line| line.range.start))
            }
            NavigationUnit::Region(kind) => choose(
                &mut self
                    .regions
                    .iter()
                    .filter(|region| region.kind == kind)
                    .map(|region| region.range.start),
            ),
        };
        next.map(|offset| self.position(offset)).transpose()
    }

    pub fn text_between(
        &self,
        anchor: AccessibilityPosition,
        focus: AccessibilityPosition,
    ) -> Result<&str> {
        let anchor = self.check_position(anchor)?;
        let focus = self.check_position(focus)?;
        Ok(&self.text[anchor.min(focus)..anchor.max(focus)])
    }

    /// Apply a half-open text range. A collapsed range clears selection; it
    /// cannot move a process-owned terminal cursor. No process input is sent.
    /// Native copying trims line-end padding and final hard line breaks.
    pub fn select_session(
        &self,
        session: &mut Session,
        anchor: AccessibilityPosition,
        focus: AccessibilityPosition,
    ) -> Result<()> {
        self.check_target(session.id(), session.revision())?;
        let selection = self.native_selection(anchor, focus)?;
        session.accessibility_select_native(self.revision, selection)
    }

    /// Changes only this view, including selections in retained history.
    pub fn select_view(
        &self,
        view: &mut View,
        anchor: AccessibilityPosition,
        focus: AccessibilityPosition,
    ) -> Result<()> {
        self.check_target(view.id(), view.revision())?;
        let selection = self.native_selection(anchor, focus)?;
        view.accessibility_select_native(self.revision, selection)
    }

    fn check_target(&self, source: SessionId, revision: u64) -> Result<()> {
        if source != self.source || revision != self.revision {
            return Err(Error::new(
                ErrorKind::Rejected,
                "stale or foreign accessibility snapshot",
            ));
        }
        Ok(())
    }

    fn native_selection(
        &self,
        anchor: AccessibilityPosition,
        focus: AccessibilityPosition,
    ) -> Result<Option<NativeSelection>> {
        let anchor = self.check_position(anchor)?;
        let focus = self.check_position(focus)?;
        if anchor == focus {
            return Ok(None);
        }
        let first = self
            .cells
            .iter()
            .find(|cell| cell.range.start == anchor.min(focus))
            .ok_or_else(|| Error::invalid("selection start is outside text"))?;
        let last = self
            .cells
            .iter()
            .rev()
            .find(|cell| cell.range.start < anchor.max(focus))
            .ok_or_else(|| Error::invalid("selection end is outside text"))?;
        let start = Coordinate {
            x: first.point.column,
            y: first.point.row,
        };
        let end = Coordinate {
            x: last
                .point
                .column
                .saturating_add(u16::from(last.width.saturating_sub(1)))
                .min(self.columns - 1),
            y: last.point.row,
        };
        Ok(Some(if anchor < focus {
            NativeSelection { start, end }
        } else {
            NativeSelection {
                start: end,
                end: start,
            }
        }))
    }
}

#[derive(Clone, Copy)]
pub(crate) struct NativeSelection {
    pub start: Coordinate,
    pub end: Coordinate,
}

pub(crate) fn set_native_selection(
    terminal: &libghostty_vt::Terminal<'_, '_>,
    selection: Option<NativeSelection>,
) -> Result<()> {
    let selection = selection
        .map(|selection| {
            let start = terminal.grid_ref(libghostty_vt::point::Point::Screen(selection.start))?;
            let end = terminal.grid_ref(libghostty_vt::point::Point::Screen(selection.end))?;
            Ok::<_, Error>(terminal.select(start, end, false))
        })
        .transpose()?;
    terminal.set_selection(selection)?;
    Ok(())
}

#[cfg(test)]
mod tests;
