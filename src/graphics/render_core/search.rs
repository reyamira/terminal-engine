use super::Source;
use crate::{Error, ErrorKind, Result};
use libghostty_vt::{
    Terminal,
    point::{Coordinate, Point, Space},
    screen::CellWide,
    search::{MatchBuffer, Search},
    selection::Selection,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SearchHighlight {
    Match,
    ActiveMatch,
}

/// Inclusive viewport offsets. Native search owns the actual matches and pins.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Range {
    start: u64,
    end: u64,
}

#[derive(Default)]
pub(crate) struct SearchHighlights {
    columns: u32,
    ranges: Vec<Range>,
    selected: Option<Range>,
    previous_columns: u32,
    previous_ranges: Vec<Range>,
    previous_selected: Option<Range>,
    captured: Option<uuid::Uuid>,
}

impl SearchHighlights {
    /// Read the bound native search, not the host's last search response.
    /// That response can be stale after output, scroll, or an active-screen switch.
    pub(crate) fn update(&mut self, source: &mut Source<'_>) -> Result<bool> {
        self.update_bounded(source, usize::MAX)
    }

    /// Bound detached search storage before copying or collecting native ranges.
    pub(crate) fn update_bounded(&mut self, source: &mut Source<'_>, bytes: usize) -> Result<bool> {
        let range_limit = bytes / std::mem::size_of::<Range>();
        if let Source::Captured(frame) = source {
            if self.captured == Some(frame.id) {
                if self.ranges.len() > range_limit {
                    return Err(capture_limit());
                }
                return Ok(false);
            }
        }
        self.captured = None;
        let (columns, rows) = {
            let frame = source.frame()?;
            (frame.columns, frame.rows)
        };
        self.previous_columns = self.columns;
        self.columns = columns;
        std::mem::swap(&mut self.ranges, &mut self.previous_ranges);
        self.ranges.clear();
        self.previous_selected = self.selected.take();
        if let Source::Captured(frame) = source {
            let search = &frame.search;
            if search.ranges.len() > range_limit {
                return Err(capture_limit());
            }
            self.ranges.try_reserve_exact(search.ranges.len())?;
            self.ranges.extend_from_slice(&search.ranges);
            self.selected = search.selected;
            self.captured = Some(frame.id);
        } else {
            source.with_search(|terminal, search, storage| {
                self.capture(terminal, search, storage, rows, range_limit)
            })?;
        }
        Ok(self.columns != self.previous_columns
            || self.ranges != self.previous_ranges
            || self.selected != self.previous_selected)
    }

    fn capture(
        &mut self,
        terminal: &Terminal<'_, '_>,
        search: &mut Search<'_>,
        storage: &mut MatchBuffer,
        rows: u32,
        range_limit: usize,
    ) -> Result<()> {
        // selected_match performs the same bounded feed as native rendering.
        let selected = search.selected_match(terminal)?;
        if self.columns == 0 || rows == 0 || search.needle()?.is_none_or(|needle| needle.is_empty())
        {
            return Ok(());
        }
        let first = terminal.grid_ref(Point::Viewport(Coordinate { x: 0, y: 0 }))?;
        let origin = terminal
            .point_from_grid_ref(first, Space::Screen)?
            .ok_or("native viewport has no screen coordinate")?;
        let origin = u64::from(origin.y) * u64::from(self.columns);
        let length = u64::from(rows) * u64::from(self.columns);
        let clip = |selection| viewport_range(terminal, selection, self.columns, origin, length);
        self.selected = selected.map(clip).transpose()?.flatten();
        for selection in search.viewport_matches(terminal, storage)? {
            if let Some(range) = clip(selection)? {
                if self.ranges.len() == range_limit {
                    return Err(capture_limit());
                }
                if self.ranges.len() == self.ranges.capacity() {
                    let capacity = self
                        .ranges
                        .capacity()
                        .max(4)
                        .saturating_mul(2)
                        .min(range_limit);
                    self.ranges
                        .try_reserve_exact(capacity - self.ranges.len())?;
                }
                self.ranges.push(range);
            }
        }
        // Merge overlaps once; cell lookup then needs only a binary search.
        self.ranges.sort_unstable_by_key(|range| range.start);
        let mut count = 0;
        for index in 0..self.ranges.len() {
            let range = self.ranges[index];
            if count != 0 && range.start <= self.ranges[count - 1].end + 1 {
                self.ranges[count - 1].end = self.ranges[count - 1].end.max(range.end);
            } else {
                self.ranges[count] = range;
                count += 1;
            }
        }
        self.ranges.truncate(count);
        Ok(())
    }

    pub(crate) fn at(&self, column: u32, row: u32) -> Option<SearchHighlight> {
        if column >= self.columns {
            return None;
        }
        let offset = u64::from(row) * u64::from(self.columns) + u64::from(column);
        if self
            .selected
            .is_some_and(|range| range.start <= offset && offset <= range.end)
        {
            return Some(SearchHighlight::ActiveMatch);
        }
        let index = self.ranges.partition_point(|range| range.end < offset);
        self.ranges
            .get(index)
            .filter(|range| range.start <= offset)
            .map(|_| SearchHighlight::Match)
    }

    /// Search changes need redraws even when terminal row contents did not change.
    pub(crate) fn mark_dirty(&self, dirty: &mut [bool]) {
        if self.columns != self.previous_columns {
            dirty.fill(true);
            return;
        }
        if self.columns == 0 {
            return;
        }
        for range in self
            .ranges
            .iter()
            .chain(&self.previous_ranges)
            .chain(self.selected.iter())
            .chain(self.previous_selected.iter())
        {
            let first = (range.start / u64::from(self.columns)) as usize;
            let end = (range.end / u64::from(self.columns) + 1) as usize;
            let end = end.min(dirty.len());
            if let Some(rows) = dirty.get_mut(first..end) {
                rows.fill(true);
            }
        }
    }
}

fn capture_limit() -> Error {
    Error::new(
        ErrorKind::LimitExceeded,
        "detached search capture limit exceeded",
    )
}

fn viewport_range(
    terminal: &Terminal<'_, '_>,
    selection: Selection<'_>,
    columns: u32,
    origin: u64,
    length: u64,
) -> Result<Option<Range>> {
    // Screen coordinates preserve matches crossing a viewport edge. Direct
    // viewport conversion loses such matches when either endpoint is outside.
    let Some(start) = terminal.point_from_grid_ref(selection.start(), Space::Screen)? else {
        return Ok(None);
    };
    let Some(end) = terminal.point_from_grid_ref(selection.end(), Space::Screen)? else {
        return Ok(None);
    };
    let start = u64::from(start.y) * u64::from(columns) + u64::from(start.x);
    let end = u64::from(end.y) * u64::from(columns) + u64::from(end.x);
    let (start, mut end, last_ref) = if start <= end {
        (start, end, selection.end())
    } else {
        (end, start, selection.start())
    };
    let last = origin + length - 1;
    if end < origin || start > last {
        return Ok(None);
    }
    // Native painting compares a wide tail against its head's column.
    if end % u64::from(columns) + 1 < u64::from(columns)
        && last_ref.cell()?.wide()? == CellWide::Wide
    {
        end += 1;
    }
    Ok(Some(Range {
        start: start.max(origin) - origin,
        end: end.min(last) - origin,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Frame, ScrollNavigation, Session, SessionOptions};

    fn replay(columns: u32, rows: u32, text: &[u8]) -> Session {
        let mut session = Session::replay(SessionOptions {
            columns,
            rows,
            ..Default::default()
        })
        .unwrap();
        session.feed(text).unwrap();
        session
    }

    #[test]
    fn native_search_navigation_output_and_clear_invalidate_highlights() {
        let mut session = replay(16, 3, b"find find\r\nuntouched");
        let found = session.search("find", None).unwrap();
        let active = found.selected.unwrap().start;
        let mut highlights = SearchHighlights::default();
        assert!(
            highlights
                .update(&mut Source::Session(&mut session))
                .unwrap()
        );
        assert_eq!(
            highlights.at(active.column, active.row),
            Some(SearchHighlight::ActiveMatch)
        );
        assert!(
            !highlights
                .update(&mut Source::Session(&mut session))
                .unwrap()
        );
        let next = session
            .search("find", Some("next"))
            .unwrap()
            .selected
            .unwrap()
            .start;
        assert_ne!(next.column, active.column);
        assert!(
            highlights
                .update(&mut Source::Session(&mut session))
                .unwrap()
        );
        assert_eq!(
            highlights.at(active.column, active.row),
            Some(SearchHighlight::Match)
        );
        assert_eq!(
            highlights.at(next.column, next.row),
            Some(SearchHighlight::ActiveMatch)
        );
        let mut dirty = [false; 3];
        highlights.mark_dirty(&mut dirty);
        assert_eq!(dirty, [true, false, false]);
        // Feed must discover a new visible match without another host search call.
        session.feed(b"\r\nfind").unwrap();
        highlights
            .update(&mut Source::Session(&mut session))
            .unwrap();
        assert_eq!(highlights.at(0, 2), Some(SearchHighlight::Match));
        session.search("", None).unwrap();
        assert!(
            highlights
                .update(&mut Source::Session(&mut session))
                .unwrap()
        );
        assert_eq!(highlights.at(next.column, next.row), None);
        assert_eq!(highlights.at(0, 2), None);
        dirty.fill(false);
        highlights.mark_dirty(&mut dirty);
        assert_eq!(dirty, [true, false, true]);
    }

    #[test]
    fn observer_search_is_local_and_detached_frames_clear_it() {
        let mut session = replay(16, 2, b"owner view");
        session.search("owner", None).unwrap();
        let mut view = session.view().unwrap();
        let mut owner = SearchHighlights::default();
        let mut observer = SearchHighlights::default();
        owner.update(&mut Source::Session(&mut session)).unwrap();
        observer.update(&mut Source::View(&mut view)).unwrap();
        assert_eq!(owner.at(0, 0), Some(SearchHighlight::ActiveMatch));
        assert_eq!(observer.at(0, 0), None);
        view.search("view", None).unwrap();
        observer.update(&mut Source::View(&mut view)).unwrap();
        assert_eq!(observer.at(6, 0), Some(SearchHighlight::ActiveMatch));
        assert_eq!(owner.at(6, 0), None);
        let frame = Frame {
            columns: 16,
            rows: 2,
            ..Default::default()
        };
        assert!(observer.update(&mut Source::Frame(&frame)).unwrap());
        assert_eq!(observer.at(6, 0), None);
        let mut dirty = [false; 2];
        observer.mark_dirty(&mut dirty);
        assert_eq!(dirty, [true, false]);
        let replacement = replay(16, 2, b"replacement");
        view.bind(&replacement).unwrap();
        observer.update(&mut Source::View(&mut view)).unwrap();
        assert_eq!(observer.at(6, 0), None);
    }

    #[test]
    fn wrapped_match_clips_at_both_viewport_edges() {
        let mut session = replay(4, 2, b"abcdefghijkl\r\nlast");
        session.search("cdefghij", None).unwrap();
        let mut highlights = SearchHighlights::default();
        session.scroll(ScrollNavigation::Top).unwrap();
        highlights
            .update(&mut Source::Session(&mut session))
            .unwrap();
        assert_eq!(highlights.at(1, 0), None);
        assert_eq!(highlights.at(2, 0), Some(SearchHighlight::ActiveMatch));
        assert_eq!(highlights.at(3, 1), Some(SearchHighlight::ActiveMatch));
        session
            .scroll(ScrollNavigation::Delta { delta: 1 })
            .unwrap();
        highlights
            .update(&mut Source::Session(&mut session))
            .unwrap();
        assert_eq!(highlights.at(0, 0), Some(SearchHighlight::ActiveMatch));
        assert_eq!(highlights.at(1, 1), Some(SearchHighlight::ActiveMatch));
        assert_eq!(highlights.at(2, 1), None);
    }

    #[test]
    fn native_search_covers_wide_tails_and_restores_primary_screen_matches() {
        let mut session = replay(8, 2, "界 界".as_bytes());
        let active = session.search("界", None).unwrap().selected.unwrap().start;
        let mut highlights = SearchHighlights::default();
        highlights
            .update(&mut Source::Session(&mut session))
            .unwrap();
        assert_eq!(
            highlights.at(active.column, 0),
            Some(SearchHighlight::ActiveMatch)
        );
        assert_eq!(
            highlights.at(active.column + 1, 0),
            Some(SearchHighlight::ActiveMatch)
        );
        let other = if active.column == 0 { 3 } else { 0 };
        assert_eq!(highlights.at(other, 0), Some(SearchHighlight::Match));
        assert_eq!(highlights.at(other + 1, 0), Some(SearchHighlight::Match));
        assert_eq!(highlights.at(2, 0), None);
        session.feed(b"\x1b[?1049hother").unwrap();
        assert!(
            highlights
                .update(&mut Source::Session(&mut session))
                .unwrap()
        );
        assert_eq!(highlights.at(active.column, 0), None);
        session.feed(b"\x1b[?1049l").unwrap();
        assert!(
            highlights
                .update(&mut Source::Session(&mut session))
                .unwrap()
        );
        assert_eq!(
            highlights.at(active.column, 0),
            Some(SearchHighlight::ActiveMatch)
        );
    }

    #[test]
    fn scene_repaints_search_changes_and_preserves_native_selection_precedence() {
        use crate::{
            SelectionInput,
            render_core::{RenderOptions, Scene, TextResources},
        };
        use std::{cell::RefCell, rc::Rc};

        let mut session = replay(16, 3, b"find find\r\nunchanged");
        let active = session
            .search("find", None)
            .unwrap()
            .selected
            .unwrap()
            .start;
        let options = RenderOptions {
            show_cursor: false,
            selection_foreground: 0x123456,
            selection_background: 0xabcdef,
            ..Default::default()
        };
        let resources = Rc::new(RefCell::new(TextResources::new(&options).unwrap()));
        let mut scene = Scene::new(resources, options.clone());
        scene.update(Source::Session(&mut session)).unwrap();
        scene.update(Source::Session(&mut session)).unwrap();
        assert!(scene.dirty.is_empty());
        session
            .select(SelectionInput {
                kind: "range".into(),
                column: active.column,
                row: active.row,
                end_column: Some(active.column + 3),
                end_row: Some(active.row),
                rectangle: false,
            })
            .unwrap();
        let mut highlights = SearchHighlights::default();
        highlights
            .update(&mut Source::Session(&mut session))
            .unwrap();
        let frame = session.frame().unwrap();
        let cell = &frame.lines[active.row as usize].cells[active.column as usize];
        assert!(cell.selected);
        let (foreground, background, _, _) = options.cell_colors(
            cell,
            highlights.at(active.column, active.row),
            frame.background,
        );
        assert_eq!(foreground, options.selection_foreground);
        assert_eq!(background, options.selection_background);
        session.clear_selection().unwrap();
        scene.update(Source::Session(&mut session)).unwrap();
        session.search("find", Some("next")).unwrap();
        scene.update(Source::Session(&mut session)).unwrap();
        assert_eq!(scene.dirty, vec![0]);
        scene.update(Source::Session(&mut session)).unwrap();
        assert!(scene.dirty.is_empty());
        session.search("", None).unwrap();
        scene.update(Source::Session(&mut session)).unwrap();
        assert_eq!(scene.dirty, vec![0]);
    }
}
