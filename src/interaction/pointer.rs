use super::*;
use crate::{KeyAction, KeyInput, MouseInput, PhysicalKey, ScrollNavigation};

impl InteractionController {
    pub(super) fn pointer_event(
        &mut self,
        target: &mut InteractionTarget<'_>,
        event: PointerEvent,
        now: Instant,
    ) -> Result<InteractionEffect> {
        if event.modifiers & !15 != 0
            || !event.column_fraction.is_finite()
            || !event.row_fraction.is_finite()
            || !(0.0..1.0).contains(&event.column_fraction)
            || !(0.0..1.0).contains(&event.row_fraction)
            || !(1..=3).contains(&event.click_count)
        {
            return Err(Error::invalid(
                "invalid pointer modifiers, fractions or click count",
            ));
        }
        let can_input = self.input_denial(target).is_none();
        if matches!(self.capture, Some(Capture::Application(_))) && !can_input {
            self.cancel_drag(target)?;
            return Ok(InteractionEffect::Ignored(
                self.input_denial(target).unwrap(),
            ));
        }
        let application = match self.capture {
            Some(Capture::Application(_)) => true,
            Some(Capture::Selection) => false,
            None => {
                can_input
                    && !event.force_selection
                    && target.writer().is_some_and(|s| s.is_alive())
                    && target.writer().unwrap().input_modes()?.mouse_tracking
            }
        };
        if application {
            let old_buttons = match self.capture {
                Some(Capture::Application(bits)) => bits,
                _ => 0,
            };
            if old_buttons == 0 && matches!(event.action, PointerAction::Release(_)) {
                return Ok(InteractionEffect::Ignored(IgnoreReason::NoCapture));
            }
            let (action, button, buttons) = match event.action {
                PointerAction::Press(button) => {
                    ("press", button.name(), old_buttons | button_bit(button))
                }
                PointerAction::Release(button) => {
                    ("release", button.name(), old_buttons & !button_bit(button))
                }
                PointerAction::Move => ("move", pressed_button(old_buttons), old_buttons),
            };
            let session = target.writer().unwrap();
            let changed_owner = !session.is_interaction_owner(self.token_namespace);
            session.claim_interaction(self.token_namespace)?;
            let size = session.info();
            // Normalize only a new authorized stream, preserving native hover
            // deduplication and every button within a captured sequence.
            if self.normalize_pointer || changed_owner {
                session.reset_mouse_capture();
                self.normalize_pointer = false;
            }
            session.mouse(MouseInput {
                action: action.into(),
                button: button.into(),
                column: event.column.clamp(0, size.columns as i32 - 1) as u32,
                row: event.row.clamp(0, size.rows as i32 - 1) as u32,
                column_fraction: event.column_fraction,
                row_fraction: event.row_fraction,
                modifiers: event.modifiers,
            })?;
            self.capture = (buttons != 0).then_some(Capture::Application(buttons));
            self.pointer = Some(event);
            self.autoscroll_due = None;
            return Ok(InteractionEffect::InputSent);
        }
        if !matches!(event.action, PointerAction::Press(_))
            && matches!(self.capture, Some(Capture::Selection))
            && !target.is_gesture_owner(self.token_namespace)
        {
            self.cancel_drag(target)?;
            return Ok(InteractionEffect::Ignored(IgnoreReason::NoCapture));
        }
        let action = match event.action {
            PointerAction::Press(MouseButton::Left) => "press",
            PointerAction::Move if matches!(self.capture, Some(Capture::Selection)) => "drag",
            PointerAction::Release(MouseButton::Left)
                if matches!(self.capture, Some(Capture::Selection)) =>
            {
                "release"
            }
            _ => return Ok(InteractionEffect::Ignored(IgnoreReason::NoCapture)),
        };
        let text = target.gesture(self.token_namespace, Self::gesture_input(event, action))?;
        self.pointer = Some(event);
        if action == "release" {
            self.capture = None;
            self.autoscroll_due = None;
        } else {
            self.capture = Some(Capture::Selection);
            if action == "drag" && target.selection_autoscroll()? {
                if self.autoscroll_due.is_none() {
                    self.autoscroll_due = now.checked_add(self.autoscroll_interval);
                }
            } else {
                self.autoscroll_due = None;
            }
        }
        Ok(InteractionEffect::SelectionChanged(text))
    }

    pub(super) fn deadline(
        &mut self,
        target: &mut InteractionTarget<'_>,
        now: Instant,
    ) -> Result<InteractionEffect> {
        let Some(due) = self.autoscroll_due else {
            return Ok(InteractionEffect::Ignored(IgnoreReason::NoDeadline));
        };
        if now < due {
            return Ok(InteractionEffect::Ignored(IgnoreReason::NoDeadline));
        }
        if !matches!(self.capture, Some(Capture::Selection))
            || !target.is_gesture_owner(self.token_namespace)
        {
            self.cancel_drag(target)?;
            return Ok(InteractionEffect::Ignored(IgnoreReason::NoCapture));
        }
        let pointer = self.pointer.unwrap();
        let text = target.gesture(
            self.token_namespace,
            Self::gesture_input(pointer, "autoscroll"),
        )?;
        // One bounded step, not a burst of missed ticks after a delayed host event.
        self.autoscroll_due = if target.selection_autoscroll()? {
            now.checked_add(self.autoscroll_interval)
        } else {
            None
        };
        Ok(InteractionEffect::SelectionChanged(text))
    }

    pub(super) fn scroll_event(
        &mut self,
        target: &mut InteractionTarget<'_>,
        event: ScrollEvent,
    ) -> Result<InteractionEffect> {
        if event.modifiers & !15 != 0 {
            return Err(Error::invalid("unsupported scroll modifiers"));
        }
        if event.delta.unsigned_abs() > 256 {
            return Err(Error::invalid(
                "scroll delta exceeds 256 rows; split host events",
            ));
        }
        if event.delta == 0 {
            return Ok(InteractionEffect::None);
        }
        if !event.force_local && self.input_denial(target).is_none() {
            let session = target.writer().unwrap();
            let modes = session.input_modes()?;
            if session.is_alive() && modes.mouse_tracking {
                session.claim_interaction(self.token_namespace)?;
                let button = if event.delta < 0 {
                    "wheel_up"
                } else {
                    "wheel_down"
                };
                session.mouse_batch((0..event.delta.unsigned_abs()).map(|_| MouseInput {
                    action: "press".into(),
                    button: button.into(),
                    column: event.column,
                    row: event.row,
                    column_fraction: 0.5,
                    row_fraction: 0.5,
                    modifiers: event.modifiers,
                }))?;
                return Ok(InteractionEffect::InputSent);
            }
            if session.is_alive() && modes.alternate_screen && modes.alternate_scroll {
                session.claim_interaction(self.token_namespace)?;
                let physical_key = if event.delta < 0 {
                    PhysicalKey::ArrowUp
                } else {
                    PhysicalKey::ArrowDown
                };
                session.keyboard_batch((0..event.delta.unsigned_abs()).map(|_| KeyInput {
                    action: KeyAction::Press,
                    physical_key,
                    modifiers: event.modifiers,
                    consumed_modifiers: 0,
                    unshifted_codepoint: None,
                    text: String::new(),
                    composing: false,
                }))?;
                return Ok(InteractionEffect::InputSent);
            }
        }
        target.scroll(ScrollNavigation::Delta {
            delta: i64::from(event.delta),
        })?;
        Ok(InteractionEffect::Scrolled)
    }
}

fn button_bit(button: MouseButton) -> u8 {
    match button {
        MouseButton::Left => 1,
        MouseButton::Middle => 2,
        MouseButton::Right => 4,
    }
}
fn pressed_button(bits: u8) -> &'static str {
    if bits & 1 != 0 {
        "left"
    } else if bits & 2 != 0 {
        "middle"
    } else if bits & 4 != 0 {
        "right"
    } else {
        "none"
    }
}
