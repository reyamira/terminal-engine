use super::{CheckedWriter, Session, inspection};
use crate::{
    Result,
    model::{
        CellPosition, ReadFormat, ReadScope, ScrollNavigation, SearchMatch, SearchResult,
        SelectionInput,
    },
};
use libghostty_vt::{
    Terminal,
    fmt::{Format, Formatter},
    point::{Point, Space},
    selection::Selection,
};

impl Session {
    pub fn scroll(&mut self, navigation: ScrollNavigation) -> Result<()> {
        let native = inspection::scroll_navigation(navigation)?;
        self.terminal.scroll_viewport(native)?;
        self.changed();
        self.refresh()?;
        Ok(())
    }

    pub(super) fn point(&self, column: u32, row: u32) -> Result<Point> {
        inspection::point(self.columns, self.rows, column, row)
    }

    pub fn select(&mut self, request: SelectionInput) -> Result<String> {
        inspection::select(&self.terminal, self.columns, self.rows, request)?;
        self.force_changed();
        self.refresh()?;
        self.selection_text()
    }

    /// Select by absolute rows, where row zero is the oldest retained line.
    ///
    /// Unlike [`Self::select`], positions can lie outside the viewport. Selecting a
    /// word or line at an empty position clears the selection.
    pub fn select_retained(
        &mut self,
        unit: crate::SelectionUnit,
        start: CellPosition,
        end: CellPosition,
    ) -> Result<()> {
        inspection::select_retained(&self.terminal, unit, start, end)?;
        self.force_changed();
        self.refresh()?;
        Ok(())
    }

    pub fn clear_selection(&mut self) -> Result<()> {
        inspection::clear_selection(&self.terminal)?;
        self.force_changed();
        self.refresh()?;
        Ok(())
    }

    pub fn selection_text(&mut self) -> Result<String> {
        inspection::selection_text(&self.terminal)
    }

    pub fn search(&mut self, query: &str, direction: Option<&str>) -> Result<SearchResult> {
        let result = inspection::search(
            &mut self.terminal,
            &mut self.search,
            &mut self.match_buffer,
            self.rows,
            query,
            direction,
        )?;
        self.changed();
        self.refresh()?;
        Ok(result)
    }

    pub fn hyperlink(&self, column: u32, row: u32) -> Result<Option<String>> {
        let grid = self.terminal.grid_ref(self.point(column, row)?)?;
        let size = match grid.hyperlink_uri(&mut []) {
            Ok(0) => return Ok(None),
            Ok(size) => size,
            Err(libghostty_vt::Error::OutOfSpace { required }) => required,
            Err(error) => return Err(error.into()),
        };
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(size)?;
        bytes.resize(size, 0);
        let size = grid.hyperlink_uri(&mut bytes)?;
        bytes.truncate(size);
        String::from_utf8(bytes)
            .map(Some)
            .map_err(crate::Error::from)
    }

    pub fn read(&self, scope: ReadScope, format: ReadFormat) -> Result<String> {
        inspection::read(
            &self.terminal,
            self.columns,
            self.rows,
            scope,
            format,
            || Ok(self.scrollback_rows as usize),
        )
    }

    /// Read plain text from the active screen, independent of viewport scrolling.
    pub fn screen_text(&self) -> Result<String> {
        self.read(ReadScope::Screen, ReadFormat::Plain)
    }
}

pub(super) fn format_selection<'t>(
    terminal: &'t Terminal<'_, '_>,
    selection: Option<Selection<'t>>,
    format: Format,
) -> Result<String> {
    let mut formatter = Formatter::new(terminal)?;
    formatter
        .set_format(format)
        .and_then(|f| f.set_trim(true))
        .and_then(|f| f.set_unwrap(true))
        .and_then(|f| f.set_selection(selection))?;
    let mut writer = CheckedWriter::default();
    // The writer only appends bytes. It never calls into this formatter or terminal.
    unsafe { formatter.format_write(&mut writer) }?;
    String::from_utf8(writer.bytes).map_err(crate::Error::from)
}

pub(super) fn selection_match(
    terminal: &Terminal<'_, '_>,
    selection: Selection<'_>,
    rows: u32,
    index: Option<usize>,
) -> Result<Option<SearchMatch>> {
    let start = terminal.point_from_grid_ref(selection.start(), Space::Viewport)?;
    let end = terminal.point_from_grid_ref(selection.end(), Space::Viewport)?;
    match (start, end) {
        (Some(start), Some(end)) if start.y < rows && end.y < rows => Ok(Some(SearchMatch {
            start: CellPosition {
                column: start.x.into(),
                row: start.y,
            },
            end: CellPosition {
                column: end.x.into(),
                row: end.y,
            },
            index,
        })),
        _ => Ok(None),
    }
}
