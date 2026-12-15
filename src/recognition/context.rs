use crate::Result;
use libghostty_vt::{
    Terminal,
    fmt::Formatter,
    point::{Coordinate, Point, Space},
};

pub(super) const MAX_TEXT_BYTES: usize = 64 * 1024;
const MAX_CONTEXT_ROWS: u32 = 256;

/// Read only continuations outside the captured viewport, not all scrollback.
pub(crate) fn line_context(
    terminal: &Terminal<'_, '_>,
    columns: u32,
    rows: u32,
    first: u32,
    last: u32,
) -> Result<(String, String)> {
    let mut prefix = String::new();
    let mut suffix = String::new();
    let mut visited = last - first + 1;
    if visited > MAX_CONTEXT_ROWS {
        return Err("logical line exceeds recognition row limit".into());
    }
    if first == 0 {
        let grid = terminal
            .grid_ref(Point::Viewport(Coordinate { x: 0, y: first }))
            .map_err(|e| e.to_string())?;
        if grid
            .row()
            .and_then(|row| row.is_wrap_continuation())
            .map_err(|e| e.to_string())?
        {
            let screen = terminal
                .point_from_grid_ref(grid, Space::Screen)
                .map_err(|e| e.to_string())?
                .ok_or("viewport row has no screen coordinate")?;
            let mut start = screen.y;
            while start > 0 {
                if visited == MAX_CONTEXT_ROWS {
                    return Err("logical line exceeds recognition row limit".into());
                }
                let previous = terminal
                    .grid_ref(Point::Screen(Coordinate { x: 0, y: start - 1 }))
                    .map_err(|e| e.to_string())?;
                let row = previous.row().map_err(|e| e.to_string())?;
                if !row.is_wrapped().map_err(|e| e.to_string())? {
                    break;
                }
                visited += 1;
                start -= 1;
                if !row.is_wrap_continuation().map_err(|e| e.to_string())? {
                    break;
                }
            }
            if start < screen.y {
                prefix = formatted_rows(terminal, columns, start, screen.y - 1)?;
            }
        }
    }
    if last + 1 == rows {
        let grid = terminal
            .grid_ref(Point::Viewport(Coordinate { x: 0, y: last }))
            .map_err(|e| e.to_string())?;
        if grid
            .row()
            .and_then(|row| row.is_wrapped())
            .map_err(|e| e.to_string())?
        {
            let screen = terminal
                .point_from_grid_ref(grid, Space::Screen)
                .map_err(|e| e.to_string())?
                .ok_or("viewport row has no screen coordinate")?;
            let total = terminal.scrollbar().map_err(|e| e.to_string())?.total;
            let mut end = screen.y;
            while u64::from(end) + 1 < total {
                if visited == MAX_CONTEXT_ROWS {
                    return Err("logical line exceeds recognition row limit".into());
                }
                end = end
                    .checked_add(1)
                    .ok_or("screen coordinate exceeds recognition range")?;
                visited += 1;
                let next = terminal
                    .grid_ref(Point::Screen(Coordinate { x: 0, y: end }))
                    .map_err(|e| e.to_string())?;
                if !next
                    .row()
                    .and_then(|row| row.is_wrapped())
                    .map_err(|e| e.to_string())?
                {
                    break;
                }
            }
            if end > screen.y {
                suffix = formatted_rows(terminal, columns, screen.y + 1, end)?;
            }
        }
    }
    Ok((prefix, suffix))
}

fn formatted_rows(
    terminal: &Terminal<'_, '_>,
    columns: u32,
    first: u32,
    last: u32,
) -> Result<String> {
    let start = terminal
        .grid_ref(Point::Screen(Coordinate { x: 0, y: first }))
        .map_err(|e| e.to_string())?;
    let end = terminal
        .grid_ref(Point::Screen(Coordinate {
            x: (columns - 1) as u16,
            y: last,
        }))
        .map_err(|e| e.to_string())?;
    let mut formatter = Formatter::new(terminal).map_err(|e| e.to_string())?;
    formatter
        .set_selection(Some(terminal.select(start, end, false)))
        .map_err(|e| e.to_string())?;
    formatter.set_unwrap(true).map_err(|e| e.to_string())?;
    formatter.set_trim(false).map_err(|e| e.to_string())?;
    let size = formatter.format_len().map_err(|e| e.to_string())?;
    if size > MAX_TEXT_BYTES {
        return Err("logical line exceeds recognition byte limit".into());
    }
    let mut bytes = vec![0; size];
    let written = formatter
        .format_buf(&mut bytes)
        .map_err(|e| e.to_string())?;
    bytes.truncate(written);
    String::from_utf8(bytes).map_err(|e| e.to_string())
}
