use super::*;
use crate::{MouseInput, ScrollNavigation};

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
            if let PointerAction::Release(button) = event.action {
                if old_buttons & button_bit(button) == 0 {
                    return Ok(InteractionEffect::Ignored(IgnoreReason::NoCapture));
                }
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
            let releasing = matches!(event.action, PointerAction::Release(_));
            if releasing {
                // A failed write may already have sent this release.
                self.capture = (buttons != 0).then_some(Capture::Application(buttons));
                self.pointer = Some(event);
                self.autoscroll_due = None;
            }
            let sent = session.mouse(MouseInput {
                action: action.into(),
                button: button.into(),
                column: event.column.clamp(0, size.columns as i32 - 1) as u32,
                row: event.row.clamp(0, size.rows as i32 - 1) as u32,
                column_fraction: event.column_fraction,
                row_fraction: event.row_fraction,
                modifiers: event.modifiers,
            });
            if releasing && sent.is_err() {
                session.reset_mouse_capture();
                let _ = self.lose_focus(target);
            }
            sent?;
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
        if action == "release" {
            self.capture = None;
            self.pointer = None;
            self.autoscroll_due = None;
        }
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
        self.scroll_axes_event(
            target,
            ScrollAxesEvent {
                horizontal: 0.0,
                vertical: f64::from(event.delta),
                column: event.column,
                row: event.row,
                modifiers: event.modifiers,
                force_local: event.force_local,
            },
        )
    }

    pub(super) fn scroll_axes_event(
        &mut self,
        target: &mut InteractionTarget<'_>,
        event: ScrollAxesEvent,
    ) -> Result<InteractionEffect> {
        if event.modifiers & !15 != 0 {
            return Err(Error::invalid("unsupported scroll modifiers"));
        }
        if !event.horizontal.is_finite()
            || !event.vertical.is_finite()
            || event.horizontal.abs() > 256.0
            || event.vertical.abs() > 256.0
        {
            return Err(Error::invalid(
                "scroll axes must be finite and at most 256 cells",
            ));
        }
        if event.horizontal == 0.0 && event.vertical == 0.0 {
            return Ok(InteractionEffect::None);
        }
        let route = if !event.force_local && self.input_denial(target).is_none() {
            let session = target.writer().unwrap();
            let modes = session.input_modes()?;
            if !session.is_alive() {
                0
            } else if modes.mouse_tracking {
                1
            } else if modes.alternate_screen && modes.alternate_scroll {
                2
            } else {
                0
            }
        } else {
            0
        };
        if route != 0 {
            // Reject bad geometry before changing accumulated fractions.
            let size = target.writer().unwrap().info();
            if event.column >= size.columns || event.row >= size.rows {
                return Err(Error::invalid("scroll position lies outside the terminal"));
            }
        }
        let context = (route, event.modifiers);
        if self.scroll_route != Some(context) {
            self.scroll_remainder = (0.0, 0.0);
            self.scroll_route = Some(context);
        }
        let horizontal = self.scroll_remainder.0 + event.horizontal;
        let vertical = self.scroll_remainder.1 + event.vertical;
        let x = horizontal.trunc() as i32;
        let y = vertical.trunc() as i32;
        if x == 0 && y == 0 {
            self.scroll_remainder = (horizontal, vertical);
            return Ok(InteractionEffect::None);
        }
        let result = match route {
            1 => {
                let session = self.input_session(target)?;
                let inputs = [
                    (x, "wheel_left", "wheel_right"),
                    (y, "wheel_up", "wheel_down"),
                ]
                .into_iter()
                .flat_map(|(delta, negative, positive)| {
                    (0..delta.unsigned_abs()).map(move |_| MouseInput {
                        action: "press".into(),
                        button: if delta < 0 { negative } else { positive }.into(),
                        column: event.column,
                        row: event.row,
                        column_fraction: 0.5,
                        row_fraction: 0.5,
                        modifiers: event.modifiers,
                    })
                });
                session.mouse_batch(inputs)?;
                InteractionEffect::InputSent
            }
            2 => {
                let session = self.input_session(target)?;
                let inputs = [
                    (x, PhysicalKey::ArrowLeft, PhysicalKey::ArrowRight),
                    (y, PhysicalKey::ArrowUp, PhysicalKey::ArrowDown),
                ]
                .into_iter()
                .flat_map(|(delta, negative, positive)| {
                    (0..delta.unsigned_abs()).map(move |_| KeyInput {
                        action: KeyAction::Press,
                        physical_key: if delta < 0 { negative } else { positive },
                        modifiers: event.modifiers,
                        consumed_modifiers: 0,
                        unshifted_codepoint: None,
                        text: String::new(),
                        composing: false,
                    })
                });
                session.keyboard_batch(inputs)?;
                InteractionEffect::InputSent
            }
            _ if y != 0 => {
                target.scroll(ScrollNavigation::Delta {
                    delta: i64::from(y),
                })?;
                InteractionEffect::Scrolled
            }
            // The terminal viewport has no horizontal scroll position.
            _ => InteractionEffect::None,
        };
        self.scroll_remainder = (horizontal - f64::from(x), vertical - f64::from(y));
        Ok(result)
    }
}

pub(super) fn button_bit(button: MouseButton) -> u8 {
    match button {
        MouseButton::Left => 1,
        MouseButton::Middle => 2,
        MouseButton::Right => 4,
        MouseButton::Eight => 8,
        MouseButton::Nine => 16,
    }
}
fn pressed_button(bits: u8) -> &'static str {
    if bits & 1 != 0 {
        "left"
    } else if bits & 2 != 0 {
        "middle"
    } else if bits & 4 != 0 {
        "right"
    } else if bits & 8 != 0 {
        "button_8"
    } else if bits & 16 != 0 {
        "button_9"
    } else {
        "none"
    }
}
