use super::{RemoteInteractionIntent, RemoteInteractionState};
use crate::{
    Error, GestureInput, InputModes, KeyInput, MouseInput, Result, ScrollNavigation, SearchResult,
    Session, SessionId, View,
};

/// One dispatch borrows a target; it never takes process or transport ownership.
#[non_exhaustive]
pub enum InteractionTarget<'a> {
    Session(&'a mut Session),
    View(&'a mut View),
    /// An observer and its source writer. Every dispatch validates their relationship.
    SessionView {
        session: &'a mut Session,
        view: &'a mut View,
    },
    #[doc(hidden)]
    Remote {
        view: &'a mut View,
        state: &'a mut RemoteInteractionState,
        intents: &'a mut Vec<RemoteInteractionIntent>,
    },
}

impl<'a> InteractionTarget<'a> {
    /// Route observer state to `view` and terminal input to its exact source session.
    pub fn session_view(session: &'a mut Session, view: &'a mut View) -> Result<Self> {
        let target = Self::SessionView { session, view };
        target.validate()?;
        Ok(target)
    }

    pub(super) fn validate(&self) -> Result<()> {
        match self {
            Self::SessionView { session, view } if session.id() != view.source_id() => Err(
                Error::invalid("interaction view belongs to another source session"),
            ),
            Self::Remote { view, state, .. } if state.binding != (view.id(), view.source_id()) => {
                Err(Error::invalid(
                    "remote interaction state belongs to another view binding",
                ))
            }
            _ => Ok(()),
        }
    }
    pub(super) fn identity(&self) -> (SessionId, bool) {
        match self {
            Self::Session(s) => (s.id(), false),
            Self::View(v) | Self::SessionView { view: v, .. } | Self::Remote { view: v, .. } => {
                (v.id(), true)
            }
        }
    }
    pub(super) fn source(&self) -> SessionId {
        match self {
            Self::Session(s) => s.id(),
            Self::View(v) | Self::SessionView { view: v, .. } | Self::Remote { view: v, .. } => {
                v.source_id()
            }
        }
    }
    pub(super) fn has_writer(&self) -> bool {
        !matches!(self, Self::View(_))
    }
    fn writer(&mut self) -> Option<&mut Session> {
        match self {
            Self::Session(s) | Self::SessionView { session: s, .. } => Some(s),
            Self::View(_) | Self::Remote { .. } => None,
        }
    }
    pub(super) fn is_interaction_owner(&self, owner: SessionId) -> bool {
        match self {
            Self::Session(s) | Self::SessionView { session: s, .. } => {
                s.is_interaction_owner(owner)
            }
            Self::View(_) => false,
            Self::Remote { state, .. } => {
                state.authority.is_some() && state.alive && state.owner == Some(owner)
            }
        }
    }
    pub(super) fn claim_interaction(&mut self, owner: SessionId) -> Result<()> {
        match self {
            Self::Remote { state, .. } => {
                if state.authority.is_none() || !state.alive {
                    return Err(Error::invalid(
                        "remote interaction has no current writer authority",
                    ));
                }
                if state.owner != Some(owner) {
                    state.preedit.clear();
                    state.owner = Some(owner);
                }
                Ok(())
            }
            _ => self
                .writer()
                .expect("input target requires a writer")
                .claim_interaction(owner),
        }
    }
    pub(super) fn input_modes(&mut self) -> Result<InputModes> {
        match self {
            Self::Remote { state, .. } => Ok(state.modes),
            _ => self
                .writer()
                .expect("input target requires a writer")
                .input_modes(),
        }
    }
    pub(super) fn is_alive(&mut self) -> bool {
        match self {
            Self::Remote { state, .. } => state.alive,
            _ => self.writer().is_some_and(|s| s.is_alive()),
        }
    }
    pub(super) fn size(&mut self) -> (u32, u32) {
        match self {
            Self::Remote { state, .. } => (state.columns, state.rows),
            _ => {
                let info = self
                    .writer()
                    .expect("input target requires a writer")
                    .info();
                (info.columns, info.rows)
            }
        }
    }
    pub(super) fn keyboard(&mut self, input: KeyInput) -> Result<()> {
        match self {
            Self::Remote { intents, .. } => {
                intents.push(RemoteInteractionIntent::Keyboard(input));
                Ok(())
            }
            _ => self
                .writer()
                .expect("input target requires a writer")
                .keyboard(input),
        }
    }
    pub(super) fn keyboard_batch(
        &mut self,
        inputs: impl IntoIterator<Item = KeyInput>,
    ) -> Result<()> {
        match self {
            Self::Remote { intents, .. } => {
                intents.extend(inputs.into_iter().map(RemoteInteractionIntent::Keyboard));
                Ok(())
            }
            _ => self
                .writer()
                .expect("input target requires a writer")
                .keyboard_batch(inputs),
        }
    }
    pub(super) fn commit_text(&mut self, text: String) -> Result<()> {
        match self {
            Self::Remote { state, intents, .. } => {
                state.preedit.clear();
                intents.push(RemoteInteractionIntent::CommitText(text));
                Ok(())
            }
            _ => self
                .writer()
                .expect("input target requires a writer")
                .commit_text(&text),
        }
    }
    pub(super) fn preedit(&mut self, text: String) -> Result<()> {
        match self {
            Self::Remote { state, .. } => {
                state.preedit = text;
                Ok(())
            }
            _ => self
                .writer()
                .expect("input target requires a writer")
                .set_preedit(&text),
        }
    }
    pub(super) fn clear_preedit(&mut self, owner: SessionId) -> Result<()> {
        match self {
            Self::Remote { state, .. } => {
                if state.owner == Some(owner) {
                    state.preedit.clear();
                }
                Ok(())
            }
            _ => self
                .writer()
                .map_or(Ok(()), |s| s.clear_interaction_preedit(owner)),
        }
    }
    pub(super) fn paste(&mut self, bytes: Vec<u8>, bracketed: bool) -> Result<()> {
        match self {
            Self::Remote { state, intents, .. } => {
                state.preedit.clear();
                intents.push(RemoteInteractionIntent::Paste { bytes, bracketed });
                Ok(())
            }
            _ => self
                .writer()
                .expect("input target requires a writer")
                .paste(&bytes),
        }
    }
    pub(super) fn focus(&mut self, focused: bool) -> Result<()> {
        match self {
            Self::Remote { intents, .. } => {
                intents.push(RemoteInteractionIntent::Focus(focused));
                Ok(())
            }
            _ => self
                .writer()
                .expect("input target requires a writer")
                .focus(focused),
        }
    }
    pub(super) fn mouse(&mut self, input: MouseInput) -> Result<()> {
        match self {
            Self::Remote { intents, .. } => {
                intents.push(RemoteInteractionIntent::Mouse(input));
                Ok(())
            }
            _ => self
                .writer()
                .expect("input target requires a writer")
                .mouse(input),
        }
    }
    pub(super) fn mouse_batch(
        &mut self,
        inputs: impl IntoIterator<Item = MouseInput>,
    ) -> Result<()> {
        match self {
            Self::Remote { intents, .. } => {
                intents.extend(inputs.into_iter().map(RemoteInteractionIntent::Mouse));
                Ok(())
            }
            _ => self
                .writer()
                .expect("input target requires a writer")
                .mouse_batch(inputs),
        }
    }
    pub(super) fn reset_mouse_capture(&mut self) {
        // Remote targets emit structured events; only local writers own an encoder.
        if let Some(session) = self.writer() {
            session.reset_mouse_capture();
        }
    }
    pub(super) fn is_gesture_owner(&self, owner: SessionId) -> bool {
        match self {
            Self::Session(s) => s.is_gesture_owner(owner),
            Self::View(v) | Self::SessionView { view: v, .. } | Self::Remote { view: v, .. } => {
                v.is_gesture_owner(owner)
            }
        }
    }
    pub(super) fn selection_autoscroll(&self) -> Result<bool> {
        match self {
            Self::Session(s) => s.selection_autoscroll(),
            Self::View(v) | Self::SessionView { view: v, .. } | Self::Remote { view: v, .. } => {
                v.selection_autoscroll()
            }
        }
    }
    pub(super) fn gesture(&mut self, owner: SessionId, input: GestureInput) -> Result<String> {
        match self {
            Self::Session(s) => s.interaction_gesture(owner, input),
            Self::View(v) | Self::SessionView { view: v, .. } | Self::Remote { view: v, .. } => {
                v.interaction_gesture(owner, input)
            }
        }
    }
    pub(super) fn scroll(&mut self, input: ScrollNavigation) -> Result<()> {
        match self {
            Self::Session(s) => s.scroll(input),
            Self::View(v) | Self::SessionView { view: v, .. } | Self::Remote { view: v, .. } => {
                v.scroll(input)
            }
        }
    }
    pub(super) fn clear_selection(&mut self) -> Result<()> {
        match self {
            Self::Session(s) => s.clear_selection(),
            Self::View(v) | Self::SessionView { view: v, .. } | Self::Remote { view: v, .. } => {
                v.clear_selection()
            }
        }
    }
    pub(super) fn selection_text(&mut self) -> Result<String> {
        match self {
            Self::Session(s) => s.selection_text(),
            Self::View(v) | Self::SessionView { view: v, .. } | Self::Remote { view: v, .. } => {
                v.selection_text()
            }
        }
    }
    pub(super) fn search(&mut self, query: &str, direction: Option<&str>) -> Result<SearchResult> {
        match self {
            Self::Session(s) => s.search(query, direction),
            Self::View(v) | Self::SessionView { view: v, .. } | Self::Remote { view: v, .. } => {
                v.search(query, direction)
            }
        }
    }
    pub(super) fn hyperlink(&self, column: u32, row: u32) -> Result<Option<String>> {
        match self {
            Self::Session(s) => s.hyperlink(column, row),
            Self::View(v) | Self::SessionView { view: v, .. } | Self::Remote { view: v, .. } => {
                v.hyperlink(column, row)
            }
        }
    }
}
