use crate::{GestureInput, Result, ScrollNavigation, SearchResult, Session, SessionId, View};

/// One dispatch borrows a target; it never takes process or transport ownership.
pub enum InteractionTarget<'a> {
    Session(&'a mut Session),
    View(&'a mut View),
}

impl InteractionTarget<'_> {
    pub(super) fn identity(&self) -> (SessionId, bool) {
        match self {
            Self::Session(s) => (s.id(), false),
            Self::View(v) => (v.id(), true),
        }
    }
    pub(super) fn source(&self) -> SessionId {
        match self {
            Self::Session(s) => s.id(),
            Self::View(v) => v.source_id(),
        }
    }
    pub(super) fn writer(&mut self) -> Option<&mut Session> {
        match self {
            Self::Session(s) => Some(s),
            Self::View(_) => None,
        }
    }
    pub(super) fn is_interaction_owner(&self, owner: SessionId) -> bool {
        match self {
            Self::Session(s) => s.is_interaction_owner(owner),
            Self::View(_) => false,
        }
    }
    pub(super) fn is_gesture_owner(&self, owner: SessionId) -> bool {
        match self {
            Self::Session(s) => s.is_gesture_owner(owner),
            Self::View(v) => v.is_gesture_owner(owner),
        }
    }
    pub(super) fn selection_autoscroll(&self) -> Result<bool> {
        match self {
            Self::Session(s) => s.selection_autoscroll(),
            Self::View(v) => v.selection_autoscroll(),
        }
    }
    pub(super) fn gesture(&mut self, owner: SessionId, input: GestureInput) -> Result<String> {
        match self {
            Self::Session(s) => s.interaction_gesture(owner, input),
            Self::View(v) => v.interaction_gesture(owner, input),
        }
    }
    pub(super) fn scroll(&mut self, input: ScrollNavigation) -> Result<()> {
        match self {
            Self::Session(s) => s.scroll(input),
            Self::View(v) => v.scroll(input),
        }
    }
    pub(super) fn clear_selection(&mut self) -> Result<()> {
        match self {
            Self::Session(s) => s.clear_selection(),
            Self::View(v) => v.clear_selection(),
        }
    }
    pub(super) fn selection_text(&mut self) -> Result<String> {
        match self {
            Self::Session(s) => s.selection_text(),
            Self::View(v) => v.selection_text(),
        }
    }
    pub(super) fn search(&mut self, query: &str, direction: Option<&str>) -> Result<SearchResult> {
        match self {
            Self::Session(s) => s.search(query, direction),
            Self::View(v) => v.search(query, direction),
        }
    }
    pub(super) fn hyperlink(&self, column: u32, row: u32) -> Result<Option<String>> {
        match self {
            Self::Session(s) => s.hyperlink(column, row),
            Self::View(v) => v.hyperlink(column, row),
        }
    }
}
