//! Independent history review. Coordinates refer to the full active screen.
use super::View;
use crate::Result;

mod state;
pub(super) use state::ReviewState;

/// A cell in the full active screen, including retained history.
/// Coordinates belong to the revision of the snapshot that supplied them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReviewPoint {
    pub column: u16,
    pub row: u32,
}

/// Inclusive endpoints, in either direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReviewSelection {
    pub start: ReviewPoint,
    pub end: ReviewPoint,
    pub rectangle: bool,
}

/// A grapheme and its cell width. Wide-character spacers are omitted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewCell {
    pub column: u16,
    pub text: String,
    pub width: u16,
}

/// A physical row. Soft-wrapped rows form one logical line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewRow {
    pub index: u32,
    pub wrapped: bool,
    pub continuation: bool,
    pub cells: Vec<ReviewCell>,
}

impl ReviewRow {
    /// Plain text with interior spaces preserved and trailing spaces removed.
    pub fn text(&self) -> String {
        let mut text = String::new();
        let mut column = 0;
        for cell in &self.cells {
            for _ in column..cell.column {
                text.push(' ');
            }
            text.push_str(&cell.text);
            column = cell.column + cell.width;
        }
        text.truncate(text.trim_end().len());
        text
    }
}

/// Each review read performs bounded native search work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewSearchProgress {
    Running,
    FeedRequired,
    Complete,
}

/// ASCII letters match without case; other UTF-8 bytes match exactly.
/// Match indices run from newest to oldest, starting at zero.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewSearch {
    pub needle: String,
    pub progress: ReviewSearchProgress,
    pub total_matches: usize,
    pub selected_index: Option<usize>,
    pub selected_match: Option<ReviewSelection>,
}

/// A review page independent of frames, normal selection, and the viewport.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewSnapshot {
    pub revision: u64,
    pub cols: u16,
    pub total_rows: u32,
    pub history_rows: u32,
    pub top_row: u32,
    pub following_live: bool,
    /// Eviction, reset, or a screen switch discarded a review anchor.
    /// Explicit navigation clears this flag.
    pub history_lost: bool,
    pub rows: Vec<ReviewRow>,
    pub selection: Option<ReviewSelection>,
    pub search: ReviewSearch,
}

impl View {
    // Detach before creating any native review handles. Once detached, a view
    // never replaces its replica except through bind, which drops review first.
    fn prepare_review(&mut self) -> Result<()> {
        self.detach()?;
        if self.review.is_none() {
            self.review = Some(ReviewState::new(&self.replica.borrow().terminal)?);
        }
        Ok(())
    }

    fn check_review_revision(&self, revision: u64) -> Result<()> {
        if revision != self.revision() {
            return Err(crate::Error::new(
                crate::ErrorKind::Rejected,
                "review coordinates belong to a stale revision",
            ));
        }
        Ok(())
    }

    /// Read one review page and advance search by bounded native work.
    /// Read again while search progress is not complete.
    pub fn review(&mut self) -> Result<ReviewSnapshot> {
        self.prepare_review()?;
        let revision = self.revision();
        let mut replica = self.replica.borrow_mut();
        self.review
            .as_mut()
            .unwrap()
            .snapshot(&mut replica.terminal, revision)
    }

    /// Seek to a full-screen row from a current review snapshot.
    /// Rows below retained history follow the live screen.
    pub fn review_seek(&mut self, revision: u64, row: u32) -> Result<()> {
        self.check_review_revision(revision)?;
        self.prepare_review()?;
        let mut replica = self.replica.borrow_mut();
        self.review
            .as_mut()
            .unwrap()
            .seek(&mut replica.terminal, row)
    }

    /// Move the review page by physical rows, clamped to retained history.
    pub fn review_scroll(&mut self, delta: i64) -> Result<()> {
        self.prepare_review()?;
        let mut replica = self.replica.borrow_mut();
        self.review
            .as_mut()
            .unwrap()
            .scroll(&mut replica.terminal, delta)
    }

    pub fn review_follow_live(&mut self) -> Result<()> {
        self.prepare_review()?;
        let mut replica = self.replica.borrow_mut();
        self.review
            .as_mut()
            .unwrap()
            .follow_live(&mut replica.terminal)
    }

    /// Set a tracked selection using coordinates from a current review snapshot.
    /// Invalid endpoints leave the previous selection intact.
    pub fn review_set_selection(
        &mut self,
        revision: u64,
        selection: Option<ReviewSelection>,
    ) -> Result<()> {
        self.check_review_revision(revision)?;
        self.prepare_review()?;
        let mut replica = self.replica.borrow_mut();
        self.review
            .as_mut()
            .unwrap()
            .set_selection(&mut replica.terminal, selection)
    }

    /// Copy with native wide-cell, rectangle, and soft-wrap rules.
    pub fn review_copy_selection(&mut self) -> Result<Option<String>> {
        self.prepare_review()?;
        let mut replica = self.replica.borrow_mut();
        self.review
            .as_mut()
            .unwrap()
            .copy_selection(&mut replica.terminal)
    }

    /// Start or update an incremental literal search. An empty needle clears it.
    pub fn review_set_needle(&mut self, needle: &str) -> Result<()> {
        self.prepare_review()?;
        let mut replica = self.replica.borrow_mut();
        self.review
            .as_mut()
            .unwrap()
            .set_needle(&mut replica.terminal, needle)
    }

    /// Select the next older or newer match, wrapping at either end.
    /// Native navigation refreshes search results before selecting a match.
    pub fn review_navigate_match(&mut self, older: bool) -> Result<()> {
        self.prepare_review()?;
        let mut replica = self.replica.borrow_mut();
        self.review
            .as_mut()
            .unwrap()
            .navigate_match(&mut replica.terminal, older)
    }

    /// Advance bounded search work and collect all matches found so far.
    /// Ordinary review reads do not allocate this full match list.
    pub fn review_matches(&mut self) -> Result<Vec<ReviewSelection>> {
        self.prepare_review()?;
        let revision = self.revision();
        let mut replica = self.replica.borrow_mut();
        self.review
            .as_mut()
            .unwrap()
            .matches(&mut replica.terminal, revision)
    }
}

#[cfg(test)]
mod tests;
