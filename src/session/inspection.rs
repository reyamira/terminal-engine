use super::{format_selection, selection_match};
use crate::{
    Result,
    model::{CursorDefaultStyle, CursorDefaults, ScrollNavigation, SearchResult, SelectionInput},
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
        return Err("cell position is outside the viewport".into());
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
        terminal.select_all().map_err(|e| e.to_string())?
    } else {
        let start = terminal
            .grid_ref(point(columns, rows, request.column, request.row)?)
            .map_err(|e| e.to_string())?;
        match request.kind.as_str() {
            "range" => {
                let end = terminal
                    .grid_ref(point(
                        columns,
                        rows,
                        request.end_column.ok_or("range requires end_column")?,
                        request.end_row.ok_or("range requires end_row")?,
                    )?)
                    .map_err(|e| e.to_string())?;
                Some(terminal.select(start, end, request.rectangle))
            }
            "word" => terminal
                .select_word(start)
                .finish()
                .map_err(|e| e.to_string())?,
            "line" => terminal
                .select_line(start)
                .finish()
                .map_err(|e| e.to_string())?,
            "output" => terminal.select_output(start).map_err(|e| e.to_string())?,
            _ => return Err("selection kind must be range, word, line, output, or all".into()),
        }
    };
    terminal
        .set_selection(selection)
        .map_err(|e| e.to_string())?;
    Ok(())
}

pub(super) fn clear_selection(terminal: &Terminal<'_, '_>) -> Result<()> {
    terminal.set_selection(None).map_err(|e| e.to_string())?;
    Ok(())
}

pub(super) fn selection_text(terminal: &Terminal<'_, '_>) -> Result<String> {
    match terminal.selection().map_err(|e| e.to_string())? {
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
            return Err("search direction must be next or previous".into());
        }
        if search
            .needle()
            .map_err(|e| e.to_string())?
            .unwrap_or_default()
            != query.as_bytes()
        {
            return Err("search navigation requires the current query".into());
        }
    } else {
        search
            .set_needle(terminal, b"")
            .map_err(|e| e.to_string())?;
        search
            .set_needle(terminal, query)
            .map_err(|e| e.to_string())?;
    }
    // Native search feeds its own work in chunks.
    search.run(terminal).map_err(|e| e.to_string())?;
    let selected = match direction {
        Some("previous") => search.select_prev(terminal).map_err(|e| e.to_string())?,
        _ if !query.is_empty() => search.select_next(terminal).map_err(|e| e.to_string())?,
        _ => None,
    };
    let selected = if let Some(selected) = selected {
        selection_match(
            terminal,
            selected.selection().map_err(|e| e.to_string())?,
            rows,
            Some(selected.index().map_err(|e| e.to_string())?),
        )?
    } else {
        None
    };
    search.feed(terminal).map_err(|e| e.to_string())?;
    let mut visible = Vec::new();
    for selection in search
        .viewport_matches(terminal, matches)
        .map_err(|e| e.to_string())?
    {
        if let Some(found) = selection_match(terminal, selection, rows, None)? {
            visible.push(found);
        }
    }
    Ok(SearchResult {
        query: query.into(),
        total_matches: search.total_matches().map_err(|e| e.to_string())?,
        matches: visible,
        selected,
    })
}

pub(super) fn parse_format(format: &str) -> Result<Format> {
    match format {
        "plain" => Ok(Format::Plain),
        "vt" => Ok(Format::Vt),
        "html" => Ok(Format::Html),
        _ => Err("format must be plain, vt, or html".into()),
    }
}

pub(super) fn read(
    terminal: &Terminal<'_, '_>,
    columns: u32,
    rows: u32,
    scope: &str,
    format: Format,
    history_rows: impl FnOnce() -> Result<usize>,
) -> Result<String> {
    let (start, end) = match scope {
        "viewport" => (
            Point::Viewport(Coordinate { x: 0, y: 0 }),
            Point::Viewport(Coordinate {
                x: (columns - 1) as u16,
                y: rows - 1,
            }),
        ),
        "screen" => (
            Point::Active(Coordinate { x: 0, y: 0 }),
            Point::Active(Coordinate {
                x: (columns - 1) as u16,
                y: rows - 1,
            }),
        ),
        "history" => {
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
        _ => return Err("scope must be viewport, screen, or history".into()),
    };
    let start = terminal.grid_ref(start).map_err(|e| e.to_string())?;
    let end = terminal.grid_ref(end).map_err(|e| e.to_string())?;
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
    terminal
        .set_default_cursor_style(style)
        .map_err(|e| e.to_string())?;
    terminal
        .set_default_cursor_blink(defaults.blink)
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(feature = "recognition")]
impl super::Session {
    pub(crate) fn recognition_context(&self, first: u32, last: u32) -> Result<(String, String)> {
        crate::recognition::line_context(&self.terminal, self.columns, self.rows, first, last)
    }
}
