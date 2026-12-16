use super::{
    ReviewCell, ReviewPoint, ReviewRow, ReviewSearch, ReviewSearchProgress, ReviewSelection,
    ReviewSnapshot,
};
use crate::{Result, session::format_selection};
use libghostty_vt::{
    Terminal,
    fmt::Format,
    grid_ref::{GridRef, TrackedGridRef},
    point::{Coordinate, Point, Space},
    screen::{CellWide, Screen},
    search::{MatchBuffer, Scroll, Search, Status},
    selection::Selection,
};

struct TrackedSelection {
    start: TrackedGridRef,
    end: TrackedGridRef,
    rectangle: bool,
}

struct Metadata {
    cols: u16,
    rows: u16,
    total: u32,
    history: u32,
    screen: Screen,
}

pub(in crate::runtime::session::view) struct ReviewState {
    top: Option<TrackedGridRef>,
    selection: Option<TrackedSelection>,
    search: Search<'static>,
    matches: MatchBuffer,
    screen: Screen,
    fed_revision: Option<u64>,
    history_lost: bool,
}

impl ReviewState {
    pub(super) fn new(terminal: &Terminal<'_, '_>) -> Result<Self> {
        let mut search = Search::new(terminal)?;
        search.set_scroll(Scroll::None)?;
        Ok(Self {
            top: None,
            selection: None,
            search,
            matches: MatchBuffer::new(),
            screen: terminal.active_screen()?,
            fed_revision: None,
            history_lost: false,
        })
    }

    fn reconcile(&mut self, terminal: &mut Terminal<'_, '_>) -> Result<Metadata> {
        let metadata = Metadata {
            cols: terminal.cols()?,
            rows: terminal.rows()?,
            total: u32::try_from(terminal.total_rows()?)
                .map_err(|_| "history exceeds native row coordinates")?,
            history: u32::try_from(terminal.scrollback_rows()?)
                .map_err(|_| "history exceeds native row coordinates")?,
            screen: terminal.active_screen()?,
        };
        if metadata.screen != self.screen {
            self.history_lost |= self.top.is_some() || self.selection.is_some();
            self.top = None;
            self.selection = None;
            self.screen = metadata.screen;
            self.fed_revision = None;
        }
        if let Some(top) = &self.top
            && top.point(Space::Screen)?.is_none()
        {
            self.history_lost = true;
            self.set_top(terminal, 0, &metadata)?;
        }
        if let Some(selection) = &self.selection
            && (selection.start.point(Space::Screen)?.is_none()
                || selection.end.point(Space::Screen)?.is_none())
        {
            self.history_lost = true;
            self.selection = None;
        }
        Ok(metadata)
    }

    fn top_row(&self, metadata: &Metadata) -> Result<u32> {
        Ok(match &self.top {
            Some(top) => top
                .point(Space::Screen)?
                .map_or(0, |point| point.y)
                .min(metadata.history),
            None => metadata.history,
        })
    }

    fn set_top(
        &mut self,
        terminal: &mut Terminal<'_, '_>,
        row: u32,
        metadata: &Metadata,
    ) -> Result<()> {
        if row == metadata.history {
            self.top = None;
        } else if let Some(top) = &mut self.top {
            top.set(terminal, Point::Screen(Coordinate { x: 0, y: row }))?;
        } else {
            self.top = Some(terminal.track_grid_ref(Point::Screen(Coordinate { x: 0, y: row }))?);
        }
        Ok(())
    }

    pub(super) fn seek(&mut self, terminal: &mut Terminal<'_, '_>, row: u32) -> Result<()> {
        let metadata = self.reconcile(terminal)?;
        self.set_top(terminal, row.min(metadata.history), &metadata)?;
        self.history_lost = false;
        Ok(())
    }

    pub(super) fn scroll(&mut self, terminal: &mut Terminal<'_, '_>, delta: i64) -> Result<()> {
        let metadata = self.reconcile(terminal)?;
        let row = (i128::from(self.top_row(&metadata)?) + i128::from(delta))
            .clamp(0, i128::from(metadata.history)) as u32;
        self.set_top(terminal, row, &metadata)?;
        self.history_lost = false;
        Ok(())
    }

    pub(super) fn follow_live(&mut self, terminal: &mut Terminal<'_, '_>) -> Result<()> {
        self.reconcile(terminal)?;
        self.top = None;
        self.history_lost = false;
        Ok(())
    }

    pub(super) fn set_needle(
        &mut self,
        terminal: &mut Terminal<'_, '_>,
        needle: &str,
    ) -> Result<()> {
        self.search.set_needle(terminal, needle)?;
        self.fed_revision = None;
        Ok(())
    }

    fn advance_search(&mut self, terminal: &Terminal<'_, '_>, revision: u64) -> Result<()> {
        if self.fed_revision != Some(revision) || self.search.status()? == Status::FeedRequired {
            self.search.feed(terminal)?;
            self.fed_revision = Some(revision);
        }
        self.search.tick()?;
        Ok(())
    }

    fn search_snapshot(&mut self, terminal: &Terminal<'_, '_>) -> Result<ReviewSearch> {
        let selected_match = if self.search.selected_index()?.is_some() {
            self.search
                .selected_match(terminal)?
                .map(|selection| selection_points(terminal, selection))
                .transpose()?
        } else {
            None
        };
        Ok(ReviewSearch {
            needle: String::from_utf8(self.search.needle()?.unwrap_or_default().to_vec())?,
            progress: match self.search.status()? {
                Status::Running => ReviewSearchProgress::Running,
                Status::FeedRequired => ReviewSearchProgress::FeedRequired,
                _ => ReviewSearchProgress::Complete,
            },
            total_matches: self.search.total_matches()?,
            selected_index: self.search.selected_index()?,
            selected_match,
        })
    }

    pub(super) fn navigate_match(
        &mut self,
        terminal: &mut Terminal<'_, '_>,
        older: bool,
    ) -> Result<()> {
        let metadata = self.reconcile(terminal)?;
        let found = if older {
            self.search.select_next(terminal)?
        } else {
            self.search.select_prev(terminal)?
        };
        let Some(found) = found else { return Ok(()) };
        let selection = selection_points(terminal, found.selection()?)?;
        self.set_selection(terminal, Some(selection))?;
        let row = selection.start.row.min(selection.end.row);
        let top = self.top_row(&metadata)?;
        if row < top
            || selection.start.row.max(selection.end.row)
                >= top.saturating_add(u32::from(metadata.rows))
        {
            self.set_top(terminal, row.min(metadata.history), &metadata)?;
        }
        self.history_lost = false;
        Ok(())
    }

    pub(super) fn matches(
        &mut self,
        terminal: &mut Terminal<'_, '_>,
        revision: u64,
    ) -> Result<Vec<ReviewSelection>> {
        self.reconcile(terminal)?;
        self.advance_search(terminal, revision)?;
        self.search
            .matches(terminal, &mut self.matches)?
            .map(|selection| selection_points(terminal, selection))
            .collect()
    }

    pub(super) fn set_selection(
        &mut self,
        terminal: &mut Terminal<'_, '_>,
        selection: Option<ReviewSelection>,
    ) -> Result<()> {
        self.reconcile(terminal)?;
        // Build both handles before replacing the previous selection.
        self.selection = match selection {
            Some(selection) => Some(TrackedSelection {
                start: terminal.track_grid_ref(native_point(selection.start))?,
                end: terminal.track_grid_ref(native_point(selection.end))?,
                rectangle: selection.rectangle,
            }),
            None => None,
        };
        Ok(())
    }

    fn selection_snapshot(&self) -> Result<Option<ReviewSelection>> {
        let Some(selection) = &self.selection else {
            return Ok(None);
        };
        let (Some(start), Some(end)) = (
            selection.start.point(Space::Screen)?,
            selection.end.point(Space::Screen)?,
        ) else {
            return Ok(None);
        };
        Ok(Some(ReviewSelection {
            start: ReviewPoint {
                column: start.x,
                row: start.y,
            },
            end: ReviewPoint {
                column: end.x,
                row: end.y,
            },
            rectangle: selection.rectangle,
        }))
    }

    pub(super) fn copy_selection(
        &mut self,
        terminal: &mut Terminal<'_, '_>,
    ) -> Result<Option<String>> {
        self.reconcile(terminal)?;
        let Some(selection) = &self.selection else {
            return Ok(None);
        };
        let (Some(start), Some(end)) = (
            selection.start.snapshot(terminal)?,
            selection.end.snapshot(terminal)?,
        ) else {
            return Ok(None);
        };
        format_selection(
            terminal,
            Some(terminal.select(start, end, selection.rectangle)),
            Format::Plain,
        )
        .map(Some)
    }

    pub(super) fn snapshot(
        &mut self,
        terminal: &mut Terminal<'_, '_>,
        revision: u64,
    ) -> Result<ReviewSnapshot> {
        let metadata = self.reconcile(terminal)?;
        self.advance_search(terminal, revision)?;
        let top_row = self.top_row(&metadata)?;
        let mut rows = Vec::with_capacity(usize::from(metadata.rows));
        for index in top_row
            ..top_row
                .saturating_add(u32::from(metadata.rows))
                .min(metadata.total)
        {
            rows.push(read_row(terminal, index, metadata.cols)?);
        }
        Ok(ReviewSnapshot {
            revision,
            cols: metadata.cols,
            total_rows: metadata.total,
            history_rows: metadata.history,
            top_row,
            following_live: self.top.is_none(),
            history_lost: self.history_lost,
            rows,
            selection: self.selection_snapshot()?,
            search: self.search_snapshot(terminal)?,
        })
    }
}

fn native_point(point: ReviewPoint) -> Point {
    Point::Screen(Coordinate {
        x: point.column,
        y: point.row,
    })
}

fn selection_points(
    terminal: &Terminal<'_, '_>,
    selection: Selection<'_>,
) -> Result<ReviewSelection> {
    let start = terminal
        .point_from_grid_ref(selection.start(), Space::Screen)?
        .ok_or("search start is outside the active screen")?;
    let end = terminal
        .point_from_grid_ref(selection.end(), Space::Screen)?
        .ok_or("search end is outside the active screen")?;
    Ok(ReviewSelection {
        start: ReviewPoint {
            column: start.x,
            row: start.y,
        },
        end: ReviewPoint {
            column: end.x,
            row: end.y,
        },
        rectangle: selection.rectangle(),
    })
}

fn read_row(terminal: &Terminal<'_, '_>, index: u32, cols: u16) -> Result<ReviewRow> {
    let row = terminal
        .grid_ref(Point::Screen(Coordinate { x: 0, y: index }))?
        .row()?;
    let mut cells = Vec::new();
    for column in 0..cols {
        let reference = terminal.grid_ref(Point::Screen(Coordinate {
            x: column,
            y: index,
        }))?;
        let cell = reference.cell()?;
        let wide = cell.wide()?;
        if !cell.has_text()? || matches!(wide, CellWide::SpacerHead | CellWide::SpacerTail) {
            continue;
        }
        cells.push(ReviewCell {
            column,
            text: grapheme(reference)?,
            width: if wide == CellWide::Wide { 2 } else { 1 },
        });
    }
    Ok(ReviewRow {
        index,
        wrapped: row.is_wrapped()?,
        continuation: row.is_wrap_continuation()?,
        cells,
    })
}

fn grapheme(reference: GridRef<'_>) -> Result<String> {
    let mut stack = ['\0'; 8];
    let mut heap;
    let scalars = match reference.graphemes(&mut stack) {
        Ok(count) => &stack[..count],
        Err(libghostty_vt::Error::OutOfSpace { required }) => {
            heap = vec!['\0'; required];
            let count = reference.graphemes(&mut heap)?;
            &heap[..count]
        }
        Err(error) => return Err(error.into()),
    };
    Ok(scalars.iter().collect())
}
