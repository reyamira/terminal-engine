use super::super::Session;
use crate::{
    Result,
    model::{GestureInput, GestureOptions},
};
use libghostty_vt::{
    point::{Coordinate, Point},
    selection::gesture,
    terminal::ScrollViewport,
};
use std::time::Duration;

impl Session {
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
        if request.modifiers & !4 != 0 {
            return Err(crate::Error::invalid(
                "native selection gestures support only the Alt rectangle modifier",
            ));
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
            return Err(crate::Error::invalid(
                "gesture fractions must be finite numbers from 0.0 through 1.0",
            ));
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
                    return Err(crate::Error::invalid("click_count must be 1..3"));
                }
                let mut event = gesture::PressEvent::new()?;
                event
                    .set_position(position.0, position.1)?
                    .set_time(self.clock.elapsed())?
                    .set_repeat_interval(Duration::from_millis(
                        self.gesture_options.multi_click_interval_ms,
                    ))?
                    .set_repeat_distance(
                        self.gesture_options
                            .multi_click_distance_px
                            .unwrap_or(f64::from(self.cell_width)),
                    )?;
                if let Some(codepoints) = &self.gesture_options.word_boundary_codepoints {
                    event.set_word_boundary_codepoints(codepoints)?;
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
                event.set_behaviors(&behaviors)?;
                let grid = self.terminal.grid_ref(Point::Viewport(point))?;
                event.apply(&mut self.gesture, &self.terminal, grid)?
            }
            "drag" => {
                let mut event = gesture::DragEvent::new()?;
                event
                    .set_position(position.0, position.1)?
                    .set_rectangle(request.modifiers & 4 != 0)?;
                if let Some(codepoints) = &self.gesture_options.word_boundary_codepoints {
                    event.set_word_boundary_codepoints(codepoints)?;
                }
                let grid = self.terminal.grid_ref(Point::Viewport(point))?;
                event.apply(&mut self.gesture, &self.terminal, grid, geometry)?
            }
            "release" => {
                let grid = self.terminal.grid_ref(Point::Viewport(point))?;
                gesture::ReleaseEvent::new()?.apply(
                    &mut self.gesture,
                    &self.terminal,
                    Some(grid),
                )?;
                return self.selection_text();
            }
            "autoscroll" => {
                let delta = match self.gesture.autoscroll(&self.terminal)? {
                    gesture::Autoscroll::Up => -1,
                    gesture::Autoscroll::Down => 1,
                    _ => 0,
                };
                if delta != 0 {
                    self.terminal
                        .scroll_viewport(ScrollViewport::Delta(delta))?;
                }
                let mut event = gesture::AutoscrollTickEvent::new()?;
                event
                    .set_position(position.0, position.1)?
                    .set_rectangle(request.modifiers & 4 != 0)?;
                if let Some(codepoints) = &self.gesture_options.word_boundary_codepoints {
                    event.set_word_boundary_codepoints(codepoints)?;
                }
                event.apply(&mut self.gesture, &self.terminal, point, geometry)?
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
        self.terminal.set_selection(selection)?;
        self.force_frame = true;
        self.changed();
        self.refresh()?;
        self.selection_text()
    }
}
