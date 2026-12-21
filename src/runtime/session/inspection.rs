use super::{format_selection, selection_match};
use crate::{
    Result,
    model::{
        CellPosition, CursorDefaultStyle, CursorDefaults, ReadFormat, ReadScope, ScrollNavigation,
        SearchResult, SelectionInput, SelectionUnit,
    },
};
use libghostty_vt::{
    Terminal,
    fmt::Format,
    point::{Coordinate, Point},
    search::{MatchBuffer, Search},
    terminal::{CursorStyle, ScrollViewport},
};

pub(super) fn point(columns: u32, rows: u32, column: u32, row: u32) -> Result<Point> {
    if column >= columns || row >= rows {
        return Err(crate::Error::invalid(
            "cell position is outside the viewport",
        ));
    }
    Ok(Point::Viewport(Coordinate {
        x: column as u16,
        y: row,
    }))
}

pub(super) fn scroll_navigation(navigation: ScrollNavigation) -> Result<ScrollViewport> {
    Ok(match navigation {
        ScrollNavigation::Top => ScrollViewport::Top,
        ScrollNavigation::Bottom => ScrollViewport::Bottom,
        ScrollNavigation::Row { row } => {
            ScrollViewport::Row(usize::try_from(row).map_err(|_| "row exceeds native range")?)
        }
        ScrollNavigation::Delta { delta } => {
            ScrollViewport::Delta(isize::try_from(delta).map_err(|_| "delta exceeds native range")?)
        }
        ScrollNavigation::Prompt { delta } => ScrollViewport::DeltaPrompt(
            isize::try_from(delta).map_err(|_| "delta exceeds native range")?,
        ),
    })
}

pub(super) fn select(
    terminal: &Terminal<'_, '_>,
    columns: u32,
    rows: u32,
    request: SelectionInput,
) -> Result<()> {
    let selection = if request.kind == "all" {
        terminal.select_all()?
    } else {
        let start = terminal.grid_ref(point(columns, rows, request.column, request.row)?)?;
        match request.kind.as_str() {
            "range" => {
                let end = terminal.grid_ref(point(
                    columns,
                    rows,
                    request
                        .end_column
                        .ok_or_else(|| crate::Error::invalid("range requires end_column"))?,
                    request
                        .end_row
                        .ok_or_else(|| crate::Error::invalid("range requires end_row"))?,
                )?)?;
                Some(terminal.select(start, end, request.rectangle))
            }
            "word" => terminal.select_word(start).finish()?,
            "line" => terminal.select_line(start).finish()?,
            "output" => terminal.select_output(start)?,
            _ => {
                return Err(crate::Error::invalid(
                    "selection kind must be range, word, line, output, or all",
                ));
            }
        }
    };
    terminal.set_selection(selection)?;
    Ok(())
}

pub(super) fn select_retained(
    terminal: &Terminal<'_, '_>,
    unit: SelectionUnit,
    start: CellPosition,
    end: CellPosition,
) -> Result<()> {
    let at = |cell: CellPosition| -> Result<_> {
        let x = u16::try_from(cell.column)
            .map_err(|_| crate::Error::invalid("column exceeds native range"))?;
        let point = Point::Screen(Coordinate { x, y: cell.row });
        Ok(terminal.grid_ref(point)?)
    };
    let start = at(start)?;
    let selection = match unit {
        SelectionUnit::Cells => Some(terminal.select(start, at(end)?, false)),
        SelectionUnit::Rectangle => Some(terminal.select(start, at(end)?, true)),
        SelectionUnit::Word => terminal.select_word(start).finish()?,
        SelectionUnit::Line => terminal.select_line(start).finish()?,
    };
    terminal.set_selection(selection)?;
    Ok(())
}

pub(super) fn clear_selection(terminal: &Terminal<'_, '_>) -> Result<()> {
    terminal.set_selection(None)?;
    Ok(())
}

pub(super) fn selection_text(terminal: &Terminal<'_, '_>) -> Result<String> {
    match terminal.selection()? {
        Some(selection) => format_selection(terminal, Some(selection), Format::Plain),
        None => Ok(String::new()),
    }
}

pub(super) fn search(
    terminal: &mut Terminal<'_, '_>,
    search: &mut Search<'_>,
    matches: &mut MatchBuffer,
    rows: u32,
    query: &str,
    direction: Option<&str>,
) -> Result<SearchResult> {
    if let Some(direction) = direction {
        if direction != "next" && direction != "previous" {
            return Err(crate::Error::invalid(
                "search direction must be next or previous",
            ));
        }
        if search.needle()?.unwrap_or_default() != query.as_bytes() {
            return Err(crate::Error::invalid(
                "search navigation requires the current query",
            ));
        }
    } else {
        search.set_needle(terminal, b"")?;
        search.set_needle(terminal, query)?;
    }
    // Native search feeds its own work in chunks.
    search.run(terminal)?;
    let selected = match direction {
        Some("previous") => search.select_prev(terminal)?,
        _ if !query.is_empty() => search.select_next(terminal)?,
        _ => None,
    };
    let selected = if let Some(selected) = selected {
        selection_match(
            terminal,
            selected.selection()?,
            rows,
            Some(selected.index()?),
        )?
    } else {
        None
    };
    search.feed(terminal)?;
    let mut visible = Vec::new();
    for selection in search.viewport_matches(terminal, matches)? {
        if let Some(found) = selection_match(terminal, selection, rows, None)? {
            visible.push(found);
        }
    }
    Ok(SearchResult {
        query: query.into(),
        total_matches: search.total_matches()?,
        matches: visible,
        selected,
    })
}

pub(super) fn read(
    terminal: &Terminal<'_, '_>,
    columns: u32,
    rows: u32,
    scope: ReadScope,
    format: ReadFormat,
    history_rows: impl FnOnce() -> Result<usize>,
) -> Result<String> {
    let (start, end) = match scope {
        ReadScope::Viewport => (
            Point::Viewport(Coordinate { x: 0, y: 0 }),
            Point::Viewport(Coordinate {
                x: (columns - 1) as u16,
                y: rows - 1,
            }),
        ),
        ReadScope::Screen => (
            Point::Active(Coordinate { x: 0, y: 0 }),
            Point::Active(Coordinate {
                x: (columns - 1) as u16,
                y: rows - 1,
            }),
        ),
        ReadScope::History => {
            let rows = history_rows()?;
            if rows == 0 {
                return Ok(String::new());
            }
            let row = u32::try_from(rows - 1)
                .map_err(|_| "scrollback row count exceeds native coordinate range")?;
            (
                Point::History(Coordinate { x: 0, y: 0 }),
                Point::History(Coordinate {
                    x: (columns - 1) as u16,
                    y: row,
                }),
            )
        }
    };
    let start = terminal.grid_ref(start)?;
    let end = terminal.grid_ref(end)?;
    let format = match format {
        ReadFormat::Plain => Format::Plain,
        ReadFormat::Vt => Format::Vt,
        ReadFormat::Html => Format::Html,
    };
    format_selection(terminal, Some(terminal.select(start, end, false)), format)
}

pub(super) fn apply_cursor_defaults(
    terminal: &mut Terminal<'_, '_>,
    defaults: CursorDefaults,
) -> Result<()> {
    let style = defaults.style.map(|style| match style {
        CursorDefaultStyle::Block => CursorStyle::Block,
        CursorDefaultStyle::Bar => CursorStyle::Bar,
        CursorDefaultStyle::Underline => CursorStyle::Underline,
        CursorDefaultStyle::Hollow => CursorStyle::BlockHollow,
    });
    terminal.set_default_cursor_style(style)?;
    terminal.set_default_cursor_blink(defaults.blink)?;
    Ok(())
}

#[cfg(feature = "recognition")]
impl super::Session {
    pub(crate) fn recognition_context(&self, first: u32, last: u32) -> Result<(String, String)> {
        crate::recognition::line_context(&self.terminal, self.columns, self.rows, first, last)
    }
}
