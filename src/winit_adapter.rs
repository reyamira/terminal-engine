//! Winit 0.30 event translation, without application shortcuts or input authority.
//!
//! Enable the optional `winit` feature. Give each focused input stream its own
//! adapter and interaction controller. Dispatch all returned events in order.
//! The controller owns terminal capture, held-key releases and wheel remainders.
//! The adapter owns only framework state and physical-to-cell conversion.

mod geometry;
mod keyboard;
#[cfg(test)]
mod tests;

pub use geometry::WinitGeometry;
pub use keyboard::physical_key;

use crate::interaction::{InteractionEvent, MouseButton, PointerAction, ScrollAxesEvent};
use crate::{KeyAction, KeyInput};
use std::sync::Arc;
use web_time::Instant;
use winit::{
    event::{ElementState, Ime, KeyEvent, Modifiers, MouseScrollDelta, WindowEvent},
    event_loop::{ControlFlow, EventLoopProxy},
    keyboard::{KeyCode, ModifiersKeyState, PhysicalKey as WinitPhysicalKey},
};

/// Framework state for one input stream. This grants no terminal input rights.
#[derive(Default)]
pub struct WinitAdapter {
    modifiers: Modifiers,
    cursor: (f64, f64),
    preedit: String,
    preedit_cursor: Option<(usize, usize)>,
    suppressed: Vec<KeyCode>,
    held_keys: Vec<WinitPhysicalKey>,
    buttons: u8,
}

impl WinitAdapter {
    /// Preserve the window-relative physical cursor when changing panes.
    pub fn set_cursor(&mut self, position: (f64, f64)) {
        self.cursor = position;
    }

    pub fn cursor(&self) -> (f64, f64) {
        self.cursor
    }

    pub fn preedit(&self) -> &str {
        &self.preedit
    }

    /// Winit's byte-indexed selection in the preedit, or a hidden IME cursor.
    pub fn preedit_cursor(&self) -> Option<(usize, usize)> {
        self.preedit_cursor
    }

    /// Clear adapter composition after an explicit host paste or cancellation.
    /// This does not send an event to the terminal.
    pub fn clear_preedit(&mut self) {
        self.preedit.clear();
        self.preedit_cursor = None;
    }

    /// Cancel framework capture while retaining the window cursor and modifiers.
    /// Dispatch `InteractionEvent::Cancel` before resetting a live controller.
    pub fn reset(&mut self) {
        self.clear_preedit();
        self.suppressed.clear();
        self.held_keys.clear();
        self.buttons = 0;
    }

    /// Suppress a host-consumed shortcut press, its repeats and its release.
    /// Call before normalizing the consumed press, not after dispatching it.
    /// A release for an earlier forwarded press still passes through.
    pub fn suppress_key(&mut self, key: KeyCode) {
        if !self.suppressed.contains(&key) {
            self.suppressed.push(key);
        }
    }

    /// Engine modifier bits, including right-side bits where Winit provides them.
    /// Winit does not report Caps Lock or Num Lock state in `Modifiers`.
    pub fn modifiers(&self) -> u32 {
        let state = self.modifiers.state();
        u32::from(state.shift_key())
            | (u32::from(state.control_key()) << 1)
            | (u32::from(state.alt_key()) << 2)
            | (u32::from(state.super_key()) << 3)
            | (u32::from(
                state.shift_key() && self.modifiers.rshift_state() == ModifiersKeyState::Pressed,
            ) << 6)
            | (u32::from(
                state.control_key()
                    && self.modifiers.rcontrol_state() == ModifiersKeyState::Pressed,
            ) << 7)
            | (u32::from(
                state.alt_key() && self.modifiers.ralt_state() == ModifiersKeyState::Pressed,
            ) << 8)
            | (u32::from(
                state.super_key() && self.modifiers.rsuper_state() == ModifiersKeyState::Pressed,
            ) << 9)
    }

    /// Convert a physical event without updating held-key state.
    /// Winit has no consumed-modifier mask: Shift producing text and Ctrl+Alt
    /// changing layout text are estimated. Hosts with an exact mask can replace
    /// `consumed_modifiers` on the result before dispatch.
    pub fn key_input(&self, event: &KeyEvent) -> KeyInput {
        keyboard::key_input(event, self.modifiers(), !self.preedit.is_empty())
    }

    /// Translate one window event. Unsupported events produce no input.
    ///
    /// Coordinates and wheel pixels use physical pixels. Wheel axes retain
    /// fractions, reverse Winit's sign, and clamp each axis to 256 cells.
    /// The controller accumulates fractions and chooses the terminal route.
    /// The host sets pointer `force_selection` or wheel `force_local` when wanted;
    /// this adapter assigns no meaning to Shift, shortcuts or clipboard access.
    ///
    /// `Focus(false)` clears adapter state and lets the controller release held
    /// input. Reset both owners before changing the input target or authority.
    /// An untranslatable captured button release cancels both owners' input state.
    /// State updates happen immediately, even if the iterator is dropped.
    /// The owned event batch needs no container allocation.
    pub fn normalize(
        &mut self,
        event: &WindowEvent,
        geometry: WinitGeometry,
    ) -> impl Iterator<Item = InteractionEvent> + use<> {
        self.normalize_events(event, geometry).into_iter().flatten()
    }

    fn normalize_events(
        &mut self,
        event: &WindowEvent,
        geometry: WinitGeometry,
    ) -> [Option<InteractionEvent>; 2] {
        let input = match event {
            WindowEvent::ModifiersChanged(modifiers) => {
                self.modifiers = *modifiers;
                None
            }
            WindowEvent::KeyboardInput {
                event,
                is_synthetic,
                ..
            } => {
                if *is_synthetic {
                    return [None, None];
                }
                self.keyboard(event).map(InteractionEvent::Keyboard)
            }
            WindowEvent::Ime(Ime::Preedit(text, cursor)) => {
                self.preedit.clone_from(text);
                self.preedit_cursor = *cursor;
                Some(InteractionEvent::Preedit(text.clone()))
            }
            WindowEvent::Ime(Ime::Commit(text)) => {
                let clear_preedit = !self.preedit.is_empty();
                self.clear_preedit();
                if clear_preedit {
                    return [
                        Some(InteractionEvent::Preedit(String::new())),
                        Some(InteractionEvent::CommitText(text.clone())),
                    ];
                }
                Some(InteractionEvent::CommitText(text.clone()))
            }
            WindowEvent::Ime(Ime::Disabled) => {
                self.clear_preedit();
                Some(InteractionEvent::Preedit(String::new()))
            }
            WindowEvent::Focused(focused) => {
                if !focused {
                    self.reset();
                    self.modifiers = Modifiers::default();
                }
                Some(InteractionEvent::Focus(*focused))
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor = (position.x, position.y);
                self.pointer(geometry, PointerAction::Move)
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let Some((button, bit)) = mouse_button(*button) else {
                    return [None, None];
                };
                let pressed = *state == ElementState::Pressed;
                if (!geometry.contains(self.cursor) && self.buttons == 0)
                    || (!pressed && self.buttons & bit == 0)
                {
                    return [None, None];
                }
                let action = if pressed {
                    PointerAction::Press(button)
                } else {
                    PointerAction::Release(button)
                };
                let input = self.pointer(geometry, action);
                if input.is_none() && !pressed {
                    // Without release coordinates, cancel the controller's drag,
                    // autoscroll and held input instead of stranding capture.
                    self.reset();
                    return [Some(InteractionEvent::Cancel), None];
                }
                if input.is_some() {
                    if pressed {
                        self.buttons |= bit;
                    } else {
                        self.buttons &= !bit;
                    }
                }
                input
            }
            WindowEvent::MouseWheel { delta, .. } => self.wheel(geometry, *delta),
            _ => None,
        };
        [input, None]
    }

    fn keyboard(&mut self, event: &KeyEvent) -> Option<KeyInput> {
        if self.suppresses_key(event.physical_key, event.state) {
            return None;
        }
        self.track_key(event.physical_key, self.key_input(event))
    }

    fn suppresses_key(&mut self, physical_key: WinitPhysicalKey, state: ElementState) -> bool {
        let WinitPhysicalKey::Code(code) = physical_key else {
            return false;
        };
        let Some(index) = self.suppressed.iter().position(|key| *key == code) else {
            return false;
        };
        if state == ElementState::Released {
            self.suppressed.swap_remove(index);
            // Modifiers can turn a repeat into a host shortcut after its first
            // press reached the terminal. Do not strand that terminal key.
            !self.held_keys.contains(&physical_key)
        } else {
            true
        }
    }

    fn track_key(
        &mut self,
        physical_key: WinitPhysicalKey,
        mut input: KeyInput,
    ) -> Option<KeyInput> {
        let held = self.held_keys.iter().position(|key| *key == physical_key);
        if matches!(input.action, KeyAction::Release) {
            self.held_keys.swap_remove(held?);
            // A forwarded press must retain its release even during a later IME.
            input.composing = false;
            Some(input)
        } else if input.composing {
            None
        } else {
            if held.is_none() {
                self.held_keys.push(physical_key);
            }
            Some(input)
        }
    }

    fn pointer(&self, geometry: WinitGeometry, action: PointerAction) -> Option<InteractionEvent> {
        if self.buttons == 0 && !geometry.contains(self.cursor) {
            return None;
        }
        geometry
            .pointer(self.cursor, action, self.modifiers() & 15)
            .map(InteractionEvent::Pointer)
    }

    fn wheel(&self, geometry: WinitGeometry, delta: MouseScrollDelta) -> Option<InteractionEvent> {
        if !geometry.contains(self.cursor) {
            return None;
        }
        let (horizontal, vertical) = geometry.wheel(delta)?;
        let (column, row) = geometry.cell_position(self.cursor)?;
        Some(InteractionEvent::ScrollAxes(ScrollAxesEvent {
            horizontal,
            vertical,
            column: column.floor() as u32,
            row: row.floor() as u32,
            modifiers: self.modifiers() & 15,
            force_local: false,
        }))
    }
}

fn mouse_button(button: winit::event::MouseButton) -> Option<(MouseButton, u8)> {
    use winit::event::MouseButton as WinitButton;
    Some(match button {
        WinitButton::Left => (MouseButton::Left, 1),
        WinitButton::Middle => (MouseButton::Middle, 2),
        WinitButton::Right => (MouseButton::Right, 4),
        WinitButton::Back => (MouseButton::Eight, 8),
        WinitButton::Forward => (MouseButton::Nine, 16),
        _ => return None,
    })
}

/// Build the nonblocking callback used by engine services and remote drivers.
/// Install it before checking ready work. Service the engine on the owner thread
/// when the user event arrives. A closed event loop needs no further wake.
/// Producers retain their own notification coalescing; this helper never polls.
pub fn event_loop_waker<T>(proxy: EventLoopProxy<T>, event: T) -> Arc<dyn Fn() + Send + Sync>
where
    T: Clone + Send + Sync + 'static,
    EventLoopProxy<T>: Send + Sync,
{
    Arc::new(move || {
        let _ = proxy.send_event(event.clone());
    })
}

/// Sleep until the earliest engine, interaction or host deadline.
/// Pass `None` when all owners are idle. Recompute after servicing each wake.
/// This does not request redraws or service deadlines on the caller's behalf.
pub fn control_flow(deadline: Option<Instant>) -> ControlFlow {
    deadline.map_or(ControlFlow::Wait, ControlFlow::WaitUntil)
}
