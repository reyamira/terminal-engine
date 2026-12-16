use super::View;
use crate::{GestureInput, GestureOptions, Result};
use libghostty_vt::selection::gesture::Gesture;

impl View {
    pub(crate) fn selection_autoscroll(&self) -> Result<bool> {
        let replica = self.replica.borrow();
        replica.check()?;
        match &self.gesture {
            Some(gesture) => Ok(matches!(
                gesture.autoscroll(&replica.terminal)?,
                libghostty_vt::selection::gesture::Autoscroll::Up
                    | libghostty_vt::selection::gesture::Autoscroll::Down
            )),
            None => Ok(false),
        }
    }

    pub fn gesture_options(&self) -> &GestureOptions {
        &self.gesture_options
    }

    /// Reset this observer's click sequence without changing its selection.
    pub fn set_gesture_options(&mut self, options: GestureOptions) -> Result<()> {
        options.validate()?;
        if self.gesture_options != options {
            if let Some(gesture) = &mut self.gesture {
                gesture.reset(&self.replica.borrow().terminal);
            }
            self.gesture_options = options;
        }
        Ok(())
    }

    /// Native selection gestures, including multi-click, rectangle drag and autoscroll.
    /// Gestures detach this observer before creating any tracked native references.
    pub fn gesture(&mut self, request: GestureInput) -> Result<String> {
        self.detach()?;
        let mut replica = self.replica.borrow_mut();
        replica.check()?;
        if self.gesture.is_none() {
            self.gesture = Some(Gesture::new()?);
        }
        let release = request.action == "release";
        super::super::input::apply_gesture(
            &mut replica.terminal,
            self.gesture.as_mut().unwrap(),
            &self.gesture_options,
            request,
            self.clock.elapsed(),
        )?;
        if !release {
            replica.force_frame = true;
            replica.changed();
        }
        super::inspection::selection_text(&replica.terminal)
    }
}
