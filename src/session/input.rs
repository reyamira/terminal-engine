use super::{Session, temporary_file};
use crate::{
    Event as IntelligenceEvent, Result, input,
    model::{
        GestureInput, GestureOptions, KeyAction, KeyInput, KeyboardOptions, MacosOptionAsAlt,
        MouseInput, PhysicalKey,
    },
    vt,
};
use libghostty_vt::{
    key::Action,
    mode::Mode,
    mouse,
    point::{Coordinate, Point},
    screen::Screen,
    selection::gesture,
    terminal::ScrollViewport,
};
use std::{
    io::{Seek, Write},
    time::Duration,
};

impl Session {
    pub fn send(&mut self, bytes: &[u8]) -> Result<()> {
        self.outbound.submit(bytes)?;
        #[cfg(feature = "recording")]
        self.record_input(bytes);
        if !bytes.is_empty() {
            self.clear_preedit();
        }
        self.terminal
            .scroll_viewport(ScrollViewport::Bottom)
            .map_err(|e| e.to_string())?;
        self.changed();
        self.refresh()?;
        Ok(())
    }

    pub fn key(&mut self, name: &str) -> Result<()> {
        self.keyboard(input::agent_key(name)?)
    }

    /// Update host composition without writing to the terminal, PTY, or snapshot.
    /// An empty string cancels composition. Commit with keyboard, send, or paste.
    pub fn set_preedit(&mut self, text: &str) -> Result<()> {
        if text.chars().any(char::is_control) {
            return Err("preedit must not contain control characters".into());
        }
        if self.renderer.frame.preedit == text {
            return Ok(());
        }
        self.renderer.frame.preedit.clear();
        self.renderer.frame.preedit.push_str(text);
        self.changed();
        self.refresh()?;
        Ok(())
    }

    fn clear_preedit(&mut self) {
        if !self.renderer.frame.preedit.is_empty() {
            self.renderer.frame.preedit.clear();
            self.changed();
        }
    }

    pub fn keyboard_options(&self) -> KeyboardOptions {
        self.keyboard_options
    }

    pub fn set_keyboard_options(&mut self, options: KeyboardOptions) {
        self.keyboard_options = options;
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

    fn prepare_key(&mut self, input: KeyInput) -> Result<()> {
        if input.modifiers & !1023 != 0 || input.consumed_modifiers & !1023 != 0 {
            return Err("unknown keyboard modifier bits".into());
        }
        if !crate::is_valid_key_text(&input.text) {
            return Err("keyboard text must not contain C0 or DEL".into());
        }
        self.key_event
            .set_action(match input.action {
                KeyAction::Press => Action::Press,
                KeyAction::Repeat => Action::Repeat,
                KeyAction::Release => Action::Release,
            })
            .set_key(input.physical_key)
            .set_mods(input::modifiers(input.modifiers));
        self.key_event
            .set_consumed_mods(input::modifiers(input.consumed_modifiers));
        self.key_event
            .set_unshifted_codepoint(input.unshifted_codepoint.unwrap_or('\0'));
        self.key_event.set_composing(input.composing);
        self.key_event.set_utf8(if input.text.is_empty() {
            None
        } else {
            Some(input.text)
        });
        self.encoder.set_options_from_terminal(&self.terminal);
        self.encoder
            .set_macos_option_as_alt(match self.keyboard_options.macos_option_as_alt {
                MacosOptionAsAlt::False => libghostty_vt::key::OptionAsAlt::False,
                MacosOptionAsAlt::True => libghostty_vt::key::OptionAsAlt::True,
                MacosOptionAsAlt::Left => libghostty_vt::key::OptionAsAlt::Left,
                MacosOptionAsAlt::Right => libghostty_vt::key::OptionAsAlt::Right,
            });
        if let Some(mode) = self.keyboard_options.backarrow_key_mode {
            self.encoder.set_backarrow_key_mode(mode);
        }
        Ok(())
    }

    pub(super) fn encode_key(&mut self, input: KeyInput) -> Result<()> {
        self.prepare_key(input)?;
        self.encoded.clear();
        self.encoder
            .encode_to_vec(&self.key_event, &mut self.encoded)
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn keyboard(&mut self, input: KeyInput) -> Result<()> {
        self.outbound.live()?;
        let committed_text = !input.composing && !input.text.is_empty();
        let cancel = input.physical_key == PhysicalKey::Escape;
        let pressed = !matches!(input.action, KeyAction::Release);
        self.encode_key(input)?;
        let has_output = !self.encoded.is_empty();
        // Legacy releases and modifier-only events can legitimately produce no bytes.
        if has_output {
            self.outbound.submit(&self.encoded)?;
            #[cfg(feature = "recording")]
            self.record_input(&self.encoded);
        }
        self.finish_keyboard(
            pressed && (cancel || (committed_text && has_output)),
            has_output,
        )
    }

    /// Validate and encode a group before submitting it in order.
    /// Encoded backlog uses an unlinked file, not a second payload-sized buffer.
    pub fn keyboard_batch(&mut self, inputs: impl IntoIterator<Item = KeyInput>) -> Result<()> {
        self.outbound.live()?;
        let mut batch = temporary_file().map_err(|error| error.to_string())?;
        let mut clear_preedit = false;
        for input in inputs {
            let committed_text = !input.composing && !input.text.is_empty();
            let cancel = input.physical_key == PhysicalKey::Escape;
            let pressed = !matches!(input.action, KeyAction::Release);
            self.encode_key(input)?;
            let has_output = !self.encoded.is_empty();
            batch
                .write_all(&self.encoded)
                .map_err(|error| error.to_string())?;
            clear_preedit |= pressed && (cancel || (committed_text && has_output));
        }
        let has_output = batch.stream_position().map_err(|error| error.to_string())? != 0;
        batch.rewind().map_err(|error| error.to_string())?;
        if has_output {
            self.outbound.submit_reader(&mut batch)?;
            #[cfg(feature = "recording")]
            self.record_batch(&mut batch);
        }
        self.finish_keyboard(clear_preedit, has_output)
    }

    fn finish_keyboard(&mut self, clear_preedit: bool, has_output: bool) -> Result<()> {
        if clear_preedit {
            self.clear_preedit();
        }
        if !has_output {
            self.refresh()?;
            return Ok(());
        }
        self.terminal
            .scroll_viewport(ScrollViewport::Bottom)
            .map_err(|e| e.to_string())?;
        self.changed();
        self.refresh()?;
        Ok(())
    }

    /// Commit text without physical-key metadata or paste framing.
    /// C0 and DEL require explicit physical-key or raw input actions.
    pub fn commit_text(&mut self, text: &str) -> Result<()> {
        self.keyboard(KeyInput {
            action: KeyAction::Press,
            physical_key: PhysicalKey::Unidentified,
            modifiers: 0,
            consumed_modifiers: 0,
            unshifted_codepoint: None,
            text: text.into(),
            composing: false,
        })
    }

    pub fn paste(&mut self, bytes: &[u8]) -> Result<()> {
        self.outbound.live()?;
        self.check_reply()?;
        vt::paste(&mut self.terminal, &self.effects, |writer| {
            writer.write_all(bytes)
        })?;
        self.check_reply()?;
        self.clear_preedit();
        self.terminal
            .scroll_viewport(ScrollViewport::Bottom)
            .map_err(|e| e.to_string())?;
        self.changed();
        self.refresh()?;
        Ok(())
    }

    pub fn focus(&mut self, focused: bool) -> Result<()> {
        if focused {
            let mut state = self.effects.borrow_mut();
            state.apply_intelligence(IntelligenceEvent::Acknowledge);
        }
        if !focused {
            self.clear_preedit();
            self.refresh()?;
        }
        if !self.is_alive()
            || !self
                .terminal
                .mode(Mode::FOCUS_EVENT)
                .map_err(|e| e.to_string())?
        {
            return Ok(());
        }
        let event = if focused {
            libghostty_vt::focus::Event::Gained
        } else {
            libghostty_vt::focus::Event::Lost
        };
        let mut bytes = [0; 8];
        let size = event.encode(&mut bytes).map_err(|e| e.to_string())?;
        self.outbound.report(&bytes[..size])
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
            if self.terminal.mode(mode).map_err(|e| e.to_string())? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether a running application requests motion without a pressed button.
    /// Button-motion reporting remains tied to the controller's captured gesture.
    #[cfg(feature = "gpu-experiment")]
    pub fn mouse_motion_tracking(&self) -> Result<bool> {
        Ok(self.is_alive() && libghostty_vt::offscreen::mouse_motion_tracking(&self.terminal)?)
    }

    /// Whether wheel input should become cursor keys for a running alternate-screen application.
    pub fn alternate_scroll(&self) -> Result<bool> {
        Ok(self.is_alive()
            && self.terminal.active_screen().map_err(|e| e.to_string())? == Screen::Alternate
            && self
                .terminal
                .mode(Mode::ALT_SCROLL)
                .map_err(|e| e.to_string())?)
    }

    pub fn mouse(&mut self, request: MouseInput) -> Result<()> {
        self.outbound.live()?;
        let buttons = self.prepare_mouse(request, self.mouse_buttons)?;
        self.encode_mouse()?;
        if !self.encoded.is_empty() {
            self.outbound.submit(&self.encoded)?;
            #[cfg(feature = "recording")]
            self.record_input(&self.encoded);
        }
        self.mouse_buttons = buttons;
        Ok(())
    }

    /// Validate and encode a group before submitting it in order.
    /// Commit the resulting button state only after successful submission.
    pub fn mouse_batch(&mut self, inputs: impl IntoIterator<Item = MouseInput>) -> Result<()> {
        self.outbound.live()?;
        let mut batch = temporary_file().map_err(|error| error.to_string())?;
        let mut buttons = self.mouse_buttons;
        for input in inputs {
            buttons = self.prepare_mouse(input, buttons)?;
            self.encode_mouse()?;
            batch
                .write_all(&self.encoded)
                .map_err(|error| error.to_string())?;
        }
        batch.rewind().map_err(|error| error.to_string())?;
        self.outbound.submit_reader(&mut batch)?;
        #[cfg(feature = "recording")]
        self.record_batch(&mut batch);
        self.mouse_buttons = buttons;
        Ok(())
    }

    pub(super) fn prepare_mouse(&mut self, request: MouseInput, buttons: u8) -> Result<u8> {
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
            return Err("unsupported mouse modifiers".into());
        }
        let action = match request.action.as_str() {
            "press" => mouse::Action::Press,
            "release" => mouse::Action::Release,
            "move" => mouse::Action::Motion,
            _ => return Err("mouse action must be press, release, or move".into()),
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
            _ => return Err("unknown mouse button".into()),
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
        self.mouse_encoder
            .set_size(mouse::EncoderSize {
                screen_width: self.columns * self.cell_width,
                screen_height: self.rows * self.cell_height,
                cell_width: self.cell_width,
                cell_height: self.cell_height,
                ..Default::default()
            })
            .map_err(|e| e.to_string())?;
        Ok(match action {
            mouse::Action::Press => buttons | bit,
            mouse::Action::Release => buttons & !bit,
            _ => buttons,
        })
    }

    pub(super) fn encode_mouse(&mut self) -> Result<()> {
        self.encoded.clear();
        self.mouse_encoder
            .encode_to_vec(&self.mouse_event, &mut self.encoded)
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn gesture(&mut self, request: GestureInput) -> Result<String> {
        if request.modifiers & !4 != 0 {
            return Err("native selection gestures support only the Alt rectangle modifier".into());
        }
        let column = request.column.clamp(0, self.columns as i32 - 1) as u32;
        let row = request.row.clamp(0, self.rows as i32 - 1) as u32;
        let point = Coordinate {
            x: column as u16,
            y: row,
        };
        if !request.column_fraction.is_finite()
            || !request.row_fraction.is_finite()
            || !(0.0..=1.0).contains(&request.column_fraction)
            || !(0.0..=1.0).contains(&request.row_fraction)
        {
            return Err("gesture fractions must be finite numbers from 0.0 through 1.0".into());
        }
        // Native drag thresholds depend on the precise position within each cell.
        // Cell-center defaults retain native policy; supplied fractions retain pointer precision.
        let position = (
            (f64::from(request.column) + request.column_fraction) * f64::from(self.cell_width),
            (f64::from(request.row) + request.row_fraction) * f64::from(self.cell_height),
        );
        let geometry = gesture::Geometry {
            columns: self.columns,
            cell_width: self.cell_width,
            padding_left: 0,
            screen_height: self.rows * self.cell_height,
        };
        let selection = match request.action.as_str() {
            "press" => {
                if !(1..=3).contains(&request.click_count) {
                    return Err("click_count must be 1..3".into());
                }
                let mut event = gesture::PressEvent::new().map_err(|e| e.to_string())?;
                event
                    .set_position(position.0, position.1)
                    .map_err(|e| e.to_string())?
                    .set_time(self.clock.elapsed())
                    .map_err(|e| e.to_string())?
                    .set_repeat_interval(Duration::from_millis(
                        self.gesture_options.multi_click_interval_ms,
                    ))
                    .map_err(|e| e.to_string())?
                    .set_repeat_distance(
                        self.gesture_options
                            .multi_click_distance_px
                            .unwrap_or(f64::from(self.cell_width)),
                    )
                    .map_err(|e| e.to_string())?;
                if let Some(codepoints) = &self.gesture_options.word_boundary_codepoints {
                    event
                        .set_word_boundary_codepoints(codepoints)
                        .map_err(|e| e.to_string())?;
                }
                // Explicit multi-click hints choose native behavior, not a text scanner.
                let options = &self.gesture_options;
                let behaviors = if request.click_count > 1 {
                    let behavior = if request.click_count == 2 {
                        options.double_click
                    } else {
                        options.triple_click
                    };
                    gesture::Behaviors::new()
                        .with_single_click_behavior(behavior.into())
                        .with_double_click_behavior(behavior.into())
                        .with_triple_click_behavior(behavior.into())
                } else {
                    gesture::Behaviors::new()
                        .with_single_click_behavior(options.single_click.into())
                        .with_double_click_behavior(options.double_click.into())
                        .with_triple_click_behavior(options.triple_click.into())
                };
                event.set_behaviors(&behaviors).map_err(|e| e.to_string())?;
                let grid = self
                    .terminal
                    .grid_ref(Point::Viewport(point))
                    .map_err(|e| e.to_string())?;
                event
                    .apply(&mut self.gesture, &self.terminal, grid)
                    .map_err(|e| e.to_string())?
            }
            "drag" => {
                let mut event = gesture::DragEvent::new().map_err(|e| e.to_string())?;
                event
                    .set_position(position.0, position.1)
                    .map_err(|e| e.to_string())?
                    .set_rectangle(request.modifiers & 4 != 0)
                    .map_err(|e| e.to_string())?;
                if let Some(codepoints) = &self.gesture_options.word_boundary_codepoints {
                    event
                        .set_word_boundary_codepoints(codepoints)
                        .map_err(|e| e.to_string())?;
                }
                let grid = self
                    .terminal
                    .grid_ref(Point::Viewport(point))
                    .map_err(|e| e.to_string())?;
                event
                    .apply(&mut self.gesture, &self.terminal, grid, geometry)
                    .map_err(|e| e.to_string())?
            }
            "release" => {
                let grid = self
                    .terminal
                    .grid_ref(Point::Viewport(point))
                    .map_err(|e| e.to_string())?;
                gesture::ReleaseEvent::new()
                    .map_err(|e| e.to_string())?
                    .apply(&mut self.gesture, &self.terminal, Some(grid))
                    .map_err(|e| e.to_string())?;
                return self.selection_text();
            }
            "autoscroll" => {
                let delta = match self
                    .gesture
                    .autoscroll(&self.terminal)
                    .map_err(|e| e.to_string())?
                {
                    gesture::Autoscroll::Up => -1,
                    gesture::Autoscroll::Down => 1,
                    _ => 0,
                };
                if delta != 0 {
                    self.terminal
                        .scroll_viewport(ScrollViewport::Delta(delta))
                        .map_err(|e| e.to_string())?;
                }
                let mut event = gesture::AutoscrollTickEvent::new().map_err(|e| e.to_string())?;
                event
                    .set_position(position.0, position.1)
                    .map_err(|e| e.to_string())?
                    .set_rectangle(request.modifiers & 4 != 0)
                    .map_err(|e| e.to_string())?;
                if let Some(codepoints) = &self.gesture_options.word_boundary_codepoints {
                    event
                        .set_word_boundary_codepoints(codepoints)
                        .map_err(|e| e.to_string())?;
                }
                event
                    .apply(&mut self.gesture, &self.terminal, point, geometry)
                    .map_err(|e| e.to_string())?
            }
            "reset" => {
                self.gesture.reset(&self.terminal);
                return self.clear_selection().map(|()| String::new());
            }
            _ => {
                return Err(
                    "gesture action must be press, drag, release, autoscroll, or reset".into(),
                );
            }
        };
        self.terminal
            .set_selection(selection)
            .map_err(|e| e.to_string())?;
        self.force_frame = true;
        self.changed();
        self.refresh()?;
        self.selection_text()
    }
}
