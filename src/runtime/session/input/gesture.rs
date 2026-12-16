mod native;
pub(crate) use native::apply;

use super::super::Session;
use crate::{
    Result,
    model::{GestureInput, GestureOptions},
};

impl Session {
    pub(crate) fn is_interaction_owner(&self, owner: crate::SessionId) -> bool {
        self.interaction_owner == Some(owner)
    }

    pub(crate) fn claim_interaction(&mut self, owner: crate::SessionId) -> Result<()> {
        if self.interaction_owner != Some(owner) {
            self.set_preedit("")?;
            self.interaction_owner = Some(owner);
        }
        Ok(())
    }

    pub(crate) fn clear_interaction_preedit(&mut self, owner: crate::SessionId) -> Result<()> {
        if self.interaction_owner == Some(owner) {
            self.set_preedit("")?;
        }
        Ok(())
    }

    pub(crate) fn is_gesture_owner(&self, owner: crate::SessionId) -> bool {
        self.gesture_owner == Some(owner)
    }

    pub(crate) fn interaction_gesture(
        &mut self,
        owner: crate::SessionId,
        request: GestureInput,
    ) -> Result<String> {
        let release = request.action == "release";
        let text = self.gesture(request)?;
        self.gesture_owner = (!release).then_some(owner);
        Ok(text)
    }

    pub(crate) fn selection_autoscroll(&self) -> Result<bool> {
        Ok(matches!(
            self.gesture.autoscroll(&self.terminal)?,
            libghostty_vt::selection::gesture::Autoscroll::Up
                | libghostty_vt::selection::gesture::Autoscroll::Down
        ))
    }

    pub fn gesture_options(&self) -> &GestureOptions {
        &self.gesture_options
    }

    /// Reset the active click sequence while preserving the visible selection.
    pub fn set_gesture_options(&mut self, options: GestureOptions) -> Result<()> {
        options.validate()?;
        if self.gesture_options != options {
            self.gesture.reset(&self.terminal);
            self.gesture_options = options;
        }
        Ok(())
    }

    pub fn gesture(&mut self, request: GestureInput) -> Result<String> {
        let release = request.action == "release";
        apply(
            &mut self.terminal,
            &mut self.gesture,
            &self.gesture_options,
            request,
            self.clock.elapsed(),
        )?;
        self.gesture_owner = None;
        if !release {
            self.force_changed();
            self.refresh()?;
        }
        self.selection_text()
    }
}
