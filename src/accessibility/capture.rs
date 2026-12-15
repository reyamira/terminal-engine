use super::*;
use libghostty_vt::{
    Terminal,
    fmt::Formatter,
    grid_ref::GridRef,
    point::{Point, Space},
    screen::{CellSemanticContent, CellWide, Screen},
};

pub(super) fn read(
    terminal: &Terminal<'_, '_>,
    source: SessionId,
    revision: u64,
    page: Option<(u32, u32)>,
) -> Result<AccessibilitySnapshot> {
    let columns = terminal.cols()?;
    let rows = u32::from(terminal.rows()?);
    let scrollbar = terminal.scrollbar()?;
    let total_rows = u32::try_from(scrollbar.total).map_err(|_| {
        Error::new(
            ErrorKind::LimitExceeded,
            "screen exceeds accessibility coordinate range",
        )
    })?;
    let (first_row, count) = page.unwrap_or((
        u32::try_from(scrollbar.offset).map_err(|_| {
            Error::new(
                ErrorKind::LimitExceeded,
                "viewport exceeds accessibility coordinate range",
            )
        })?,
        rows,
    ));
    if count == 0 || first_row >= total_rows {
        return Err(Error::invalid(
            "accessibility page is outside retained screen",
        ));
    }
    let row_count = count.min(total_rows - first_row);
    let cursor_ref = terminal.grid_ref(Point::Active(Coordinate {
        x: terminal.cursor_x()?,
        y: u32::from(terminal.cursor_y()?),
    }))?;
    let cursor_point = terminal
        .point_from_grid_ref(cursor_ref, Space::Screen)?
        .ok_or("cursor is outside active screen")?;
    let pending_wrap = terminal.is_cursor_pending_wrap()?;
    let cursor = CellPoint {
        row: cursor_point.y,
        column: cursor_point.x,
    };
    let mut snapshot = AccessibilitySnapshot {
        source,
        revision,
        columns,
        total_rows,
        first_row,
        row_count,
        alternate_screen: terminal.active_screen()? == Screen::Alternate,
        text: String::new(),
        cursor: AccessibleCursor {
            point: cursor,
            position: None,
            visible: terminal.is_cursor_visible()?,
            pending_wrap,
        },
        selection: selection(terminal)?,
        lines: Vec::new(),
        regions: Vec::new(),
        cells: Vec::new(),
    };
    let mut line_start = 0;
    let mut line_first = first_row;
    let mut continues_before = terminal
        .grid_ref(Point::Screen(Coordinate { x: 0, y: first_row }))?
        .row()?
        .is_wrap_continuation()?;
    for row_index in first_row..first_row + row_count {
        let native_row = terminal
            .grid_ref(Point::Screen(Coordinate { x: 0, y: row_index }))?
            .row()?;
        let wrapped = native_row.is_wrapped()?;
        let mut next_column = 0;
        let mut last_kind = RegionKind::Output;
        for column in 0..columns {
            let reference = terminal.grid_ref(Point::Screen(Coordinate {
                x: column,
                y: row_index,
            }))?;
            let cell = reference.cell()?;
            let wide = cell.wide()?;
            if matches!(wide, CellWide::SpacerHead | CellWide::SpacerTail) {
                continue;
            }
            if !cell.has_text()? {
                continue;
            }
            let kind = match cell.semantic_content()? {
                CellSemanticContent::Prompt => RegionKind::Prompt,
                CellSemanticContent::Input => RegionKind::Command,
                CellSemanticContent::Output => RegionKind::Output,
            };
            while next_column < column {
                append(
                    &mut snapshot,
                    " ",
                    CellPoint {
                        row: row_index,
                        column: next_column,
                    },
                    1,
                    kind,
                );
                next_column += 1;
            }
            let width = if wide == CellWide::Wide { 2 } else { 1 };
            append_grapheme(
                &mut snapshot,
                reference,
                CellPoint {
                    row: row_index,
                    column,
                },
                width,
                kind,
            )?;
            next_column = column + u16::from(width);
            last_kind = kind;
        }
        // Keep gaps before the caret addressable without speaking unused grid
        // padding. Pending-wrap cursors sit after their final printed grapheme.
        if cursor.row == row_index {
            let caret_column = if pending_wrap { columns } else { cursor.column };
            while next_column < caret_column {
                append(
                    &mut snapshot,
                    " ",
                    CellPoint {
                        row: row_index,
                        column: next_column,
                    },
                    1,
                    last_kind,
                );
                next_column += 1;
            }
            let offset = if pending_wrap {
                snapshot.text.len()
            } else {
                snapshot
                    .cells
                    .iter()
                    .find(|cell| {
                        cell.point.row == row_index
                            && cursor.column >= cell.point.column
                            && cursor.column < cell.point.column + u16::from(cell.width)
                    })
                    .map_or(snapshot.text.len(), |cell| cell.range.start)
            };
            snapshot.cursor.position = Some(AccessibilityPosition {
                source,
                revision,
                first_row,
                offset,
            });
        }
        let final_row = row_index + 1 == first_row + row_count;
        if !wrapped || final_row {
            if !wrapped && !final_row {
                append(
                    &mut snapshot,
                    "\n",
                    CellPoint {
                        row: row_index,
                        column: columns - 1,
                    },
                    0,
                    last_kind,
                );
            }
            snapshot.lines.push(LogicalLine {
                range: line_start..snapshot.text.len(),
                first_row: line_first,
                last_row: row_index,
                continues_before,
                continues_after: wrapped && final_row,
            });
            line_start = snapshot.text.len();
            line_first = row_index + 1;
            continues_before = false;
        }
    }
    Ok(snapshot)
}

fn append(
    snapshot: &mut AccessibilitySnapshot,
    text: &str,
    point: CellPoint,
    width: u8,
    kind: RegionKind,
) {
    let start = snapshot.text.len();
    snapshot.text.push_str(text);
    record(snapshot, start, point, width, kind);
}

fn record(
    snapshot: &mut AccessibilitySnapshot,
    start: usize,
    point: CellPoint,
    width: u8,
    kind: RegionKind,
) {
    let end = snapshot.text.len();
    if start == end {
        return;
    }
    snapshot.cells.push(TextCell {
        range: start..end,
        point,
        width,
        kind,
    });
    if let Some(region) = snapshot
        .regions
        .last_mut()
        .filter(|region| region.kind == kind)
    {
        region.range.end = end;
    } else {
        snapshot.regions.push(SemanticRegion {
            kind,
            range: start..end,
        });
    }
}

fn append_grapheme(
    snapshot: &mut AccessibilitySnapshot,
    reference: GridRef<'_>,
    point: CellPoint,
    width: u8,
    kind: RegionKind,
) -> Result<()> {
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
    let start = snapshot.text.len();
    snapshot.text.extend(scalars);
    record(snapshot, start, point, width, kind);
    Ok(())
}

fn selection(terminal: &Terminal<'_, '_>) -> Result<Option<AccessibleSelection>> {
    let Some(selection) = terminal.selection()? else {
        return Ok(None);
    };
    let start = terminal
        .point_from_grid_ref(selection.start(), Space::Screen)?
        .ok_or("selection start is outside active screen")?;
    let end = terminal
        .point_from_grid_ref(selection.end(), Space::Screen)?
        .ok_or("selection end is outside active screen")?;
    let mut formatter = Formatter::new(terminal)?;
    formatter.set_unwrap(true)?.set_selection(Some(selection))?;
    let mut bytes = Vec::new();
    // The writer only appends bytes and cannot reenter the terminal.
    unsafe { formatter.format_write(&mut bytes) }?;
    Ok(Some(AccessibleSelection {
        anchor: CellPoint {
            row: start.y,
            column: start.x,
        },
        focus: CellPoint {
            row: end.y,
            column: end.x,
        },
        rectangle: selection.rectangle(),
        text: String::from_utf8(bytes)?,
    }))
}
