use super::super::{Session, temporary_file};
use crate::{Result, input, model::MouseInput};
use libghostty_vt::{mode::Mode, mouse, screen::Screen};
use std::io::{Seek, Write};

impl Session {
    /// Start an authorized host pointer sequence without stale capture state.
    /// Controllers must not call this from a denied or read-only dispatch.
    pub(crate) fn reset_mouse_capture(&mut self) {
        self.mouse_buttons = 0;
        self.mouse_encoder.reset();
    }

    /// Whether a running application requests pointer reports rather than host selection.
    pub fn mouse_tracking(&self) -> Result<bool> {
        if !self.is_alive() {
            return Ok(false);
        }
        for mode in [
            Mode::X10_MOUSE,
            Mode::NORMAL_MOUSE,
            Mode::BUTTON_MOUSE,
            Mode::ANY_MOUSE,
        ] {
            if self.terminal.mode(mode)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether a running application requests motion without a pressed button.
    /// Button-motion reporting remains tied to the controller's captured gesture.
    #[cfg(feature = "native-offscreen")]
    pub fn mouse_motion_tracking(&self) -> Result<bool> {
        Ok(self.is_alive() && libghostty_vt::offscreen::mouse_motion_tracking(&self.terminal)?)
    }

    /// Whether wheel input should become cursor keys for a running alternate-screen application.
    pub fn alternate_scroll(&self) -> Result<bool> {
        Ok(self.is_alive()
            && self.terminal.active_screen()? == Screen::Alternate
            && self.terminal.mode(Mode::ALT_SCROLL)?)
    }

    pub fn mouse(&mut self, request: MouseInput) -> Result<()> {
        self.mouse_with_budget(request, usize::MAX).map(|_| ())
    }

    /// Admit one live-mode report atomically, including a receipt for an empty encoding.
    /// None means the encoded report exceeded `max_bytes`; no input was admitted.
    pub fn mouse_with_receipt(
        &mut self,
        request: MouseInput,
        max_bytes: usize,
    ) -> Result<Option<crate::InputReceipt>> {
        self.transport_diagnostics()?;
        let mut receipt = None;
        match self.admit_mouse(request, max_bytes, &mut receipt, true) {
            Ok(_) => Ok(receipt),
            Err(error) if receipt.is_some() => {
                self.effects.borrow_mut().reply_error = Some(error);
                Ok(receipt)
            }
            Err(error) => Err(error),
        }
    }

    /// Return None without submitting input or committing buttons when encoding exceeds the budget.
    /// A rejection resets native motion deduplication so later real input cannot be suppressed.
    pub(crate) fn mouse_with_budget(
        &mut self,
        request: MouseInput,
        budget: usize,
    ) -> Result<Option<usize>> {
        self.mouse_tracked_with_budget(request, budget, &mut None)
    }

    pub(crate) fn mouse_tracked_with_budget(
        &mut self,
        request: MouseInput,
        budget: usize,
        receipt: &mut Option<crate::InputReceipt>,
    ) -> Result<Option<usize>> {
        self.admit_mouse(request, budget, receipt, false)
    }

    fn admit_mouse(
        &mut self,
        request: MouseInput,
        budget: usize,
        receipt: &mut Option<crate::InputReceipt>,
        receipt_empty: bool,
    ) -> Result<Option<usize>> {
        self.outbound.live()?;
        let pointer = if self.effects.borrow().stream.captures_input() {
            Some(serde_json::to_value(&request)?)
        } else {
            None
        };
        let buttons = self.prepare_mouse(request, self.mouse_buttons)?;
        self.encode_mouse_event()?;
        let encoded_len = self.encoded.len();
        if encoded_len > budget {
            self.mouse_encoder.reset();
            return Ok(None);
        }
        if !self.encoded.is_empty() || receipt_empty {
            match self.submit_tracked(&self.encoded) {
                Ok(admitted) => *receipt = admitted,
                Err(error) => {
                    self.mouse_encoder.reset();
                    return Err(error);
                }
            }
        }
        if !self.encoded.is_empty() {
            self.observe_input(crate::stream::InputOrigin::Mouse, &self.encoded);
        }
        if let Some(pointer) = pointer {
            self.effects.borrow_mut().stream.pointer(&pointer);
        }
        self.mouse_buttons = buttons;
        self.check_reply()?;
        Ok(Some(encoded_len))
    }

    /// Validate and encode a group before submitting it in order.
    /// Commit the resulting button state only after successful submission.
    pub fn mouse_batch(&mut self, inputs: impl IntoIterator<Item = MouseInput>) -> Result<()> {
        self.outbound.live()?;
        let mut batch = temporary_file()?;
        // Keep arbitrary-size batches on the existing anonymous spool path.
        // Structured coordinates receive the same consent as raw input.
        let mut pointers = if self.effects.borrow().stream.captures_input() {
            Some(temporary_file()?)
        } else {
            None
        };
        let mut buttons = self.mouse_buttons;
        for input in inputs {
            if let Some(pointers) = &mut pointers {
                serde_json::to_writer(&mut *pointers, &input)?;
                pointers.write_all(b"\n")?;
            }
            buttons = self.prepare_mouse(input, buttons)?;
            self.encode_mouse_event()?;
            batch.write_all(&self.encoded)?;
        }
        batch.rewind()?;
        self.outbound.submit_reader(&mut batch)?;
        self.observe_input_batch(crate::stream::InputOrigin::Mouse, &mut batch);
        if let Some(mut pointers) = pointers {
            // Delivery already succeeded. Report capture failures, never resend input.
            let capture = (|| -> std::io::Result<()> {
                pointers.rewind()?;
                for pointer in
                    serde_json::Deserializer::from_reader(pointers).into_iter::<serde_json::Value>()
                {
                    self.effects.borrow_mut().stream.pointer(&pointer?);
                    if !self.effects.borrow().stream.captures_input() {
                        break;
                    }
                }
                Ok(())
            })();
            if let Err(error) = capture {
                self.effects.borrow_mut().stream.fail(error);
            }
        }
        self.mouse_buttons = buttons;
        self.check_reply()
    }

    /// Encode with live terminal modes without submitting, for hosts that own delivery.
    /// Pass every press and release, because the session tracks the pressed buttons.
    /// Empty means that the application did not request this report.
    pub fn encode_mouse(&mut self, request: MouseInput) -> Result<&[u8]> {
        let buttons = self.prepare_mouse(request, self.mouse_buttons)?;
        self.encode_mouse_event()?;
        self.mouse_buttons = buttons;
        Ok(&self.encoded)
    }

    fn prepare_mouse(&mut self, request: MouseInput, buttons: u8) -> Result<u8> {
        self.point(request.column, request.row)?;
        if !request.column_fraction.is_finite()
            || !request.row_fraction.is_finite()
            || !(0.0..1.0).contains(&request.column_fraction)
            || !(0.0..1.0).contains(&request.row_fraction)
        {
            return Err(
                "mouse fractions must be finite numbers from 0.0 inclusive to 1.0 exclusive".into(),
            );
        }
        if request.modifiers & !15 != 0 {
            return Err(crate::Error::invalid("unsupported mouse modifiers"));
        }
        let action = match request.action.as_str() {
            "press" => mouse::Action::Press,
            "release" => mouse::Action::Release,
            "move" => mouse::Action::Motion,
            _ => {
                return Err(crate::Error::invalid(
                    "mouse action must be press, release, or move",
                ));
            }
        };
        let (button, bit) = match request.button.as_str() {
            "left" => (Some(mouse::Button::Left), 1),
            "middle" => (Some(mouse::Button::Middle), 2),
            "right" => (Some(mouse::Button::Right), 4),
            "wheel_up" => (Some(mouse::Button::Four), 0),
            "wheel_down" => (Some(mouse::Button::Five), 0),
            "wheel_left" => (Some(mouse::Button::Six), 0),
            "wheel_right" => (Some(mouse::Button::Seven), 0),
            "button_8" => (Some(mouse::Button::Eight), 8),
            "button_9" => (Some(mouse::Button::Nine), 16),
            "none" => (None, 0),
            _ => return Err(crate::Error::invalid("unknown mouse button")),
        };
        self.mouse_event
            .set_action(action)
            .set_button(button)
            .set_mods(input::modifiers(request.modifiers))
            .set_position(mouse::Position {
                x: ((f64::from(request.column) + request.column_fraction)
                    * f64::from(self.cell_width)) as f32,
                y: ((f64::from(request.row) + request.row_fraction) * f64::from(self.cell_height))
                    as f32,
            });
        self.mouse_encoder.set_options_from_terminal(&self.terminal);
        self.mouse_encoder.set_any_button_pressed(buttons != 0);
        self.mouse_encoder.set_size(mouse::EncoderSize {
            screen_width: self.columns * self.cell_width,
            screen_height: self.rows * self.cell_height,
            cell_width: self.cell_width,
            cell_height: self.cell_height,
            ..Default::default()
        })?;
        Ok(match action {
            mouse::Action::Press => buttons | bit,
            mouse::Action::Release => buttons & !bit,
            _ => buttons,
        })
    }

    fn encode_mouse_event(&mut self) -> Result<()> {
        self.encoded.clear();
        self.mouse_encoder
            .encode_to_vec(&self.mouse_event, &mut self.encoded)?;
        Ok(())
    }
}
