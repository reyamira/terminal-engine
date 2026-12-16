use crate::{GestureInput, GestureOptions, Result};
use libghostty_vt::{
    Terminal,
    point::{Coordinate, Point},
    selection::gesture,
};
use std::time::Duration;

/// Apply native selection policy to either an owner or an independent view.
pub(crate) fn apply(
    terminal: &mut Terminal<'_, '_>,
    state: &mut gesture::Gesture<'_>,
    options: &GestureOptions,
    request: GestureInput,
    elapsed: Duration,
) -> Result<()> {
    if request.modifiers & !4 != 0 {
        return Err(crate::Error::invalid(
            "native selection gestures support only the Alt rectangle modifier",
        ));
    }
    let columns = u32::from(terminal.cols()?);
    let rows = u32::from(terminal.rows()?);
    let cell_width = terminal.width_px()? / columns;
    let cell_height = terminal.height_px()? / rows;
    let point = Coordinate {
        x: request.column.clamp(0, columns as i32 - 1) as u16,
        y: request.row.clamp(0, rows as i32 - 1) as u32,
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
    let position = (
        (f64::from(request.column) + request.column_fraction) * f64::from(cell_width),
        (f64::from(request.row) + request.row_fraction) * f64::from(cell_height),
    );
    let geometry = gesture::Geometry {
        columns,
        cell_width,
        padding_left: 0,
        screen_height: rows * cell_height,
    };
    let selection = match request.action.as_str() {
        "press" => {
            if !(1..=3).contains(&request.click_count) {
                return Err(crate::Error::invalid("click_count must be 1..3"));
            }
            let mut event = gesture::PressEvent::new()?;
            event
                .set_position(position.0, position.1)?
                .set_time(elapsed)?
                .set_repeat_interval(Duration::from_millis(options.multi_click_interval_ms))?
                .set_repeat_distance(
                    options
                        .multi_click_distance_px
                        .unwrap_or(f64::from(cell_width)),
                )?;
            if let Some(codepoints) = &options.word_boundary_codepoints {
                event.set_word_boundary_codepoints(codepoints)?;
            }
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
            let grid = terminal.grid_ref(Point::Viewport(point))?;
            event.apply(state, terminal, grid)?
        }
        "drag" => {
            let mut event = gesture::DragEvent::new()?;
            event
                .set_position(position.0, position.1)?
                .set_rectangle(request.modifiers & 4 != 0)?;
            if let Some(codepoints) = &options.word_boundary_codepoints {
                event.set_word_boundary_codepoints(codepoints)?;
            }
            let grid = terminal.grid_ref(Point::Viewport(point))?;
            event.apply(state, terminal, grid, geometry)?
        }
        "release" => {
            let grid = terminal.grid_ref(Point::Viewport(point))?;
            gesture::ReleaseEvent::new()?.apply(state, terminal, Some(grid))?;
            return Ok(());
        }
        "autoscroll" => {
            let mut event = gesture::AutoscrollTickEvent::new()?;
            event
                .set_position(position.0, position.1)?
                .set_rectangle(request.modifiers & 4 != 0)?;
            if let Some(codepoints) = &options.word_boundary_codepoints {
                event.set_word_boundary_codepoints(codepoints)?;
            }
            event.apply(state, terminal, point, geometry)?
        }
        "reset" => {
            state.reset(terminal);
            terminal.set_selection(None)?;
            return Ok(());
        }
        _ => {
            return Err("gesture action must be press, drag, release, autoscroll, or reset".into());
        }
    };
    // A native tick cancels itself when its tracked press no longer belongs to
    // the active screen. Preserve the visible selection in that case.
    if request.action == "autoscroll" && selection.is_none() {
        return Ok(());
    }
    terminal.set_selection(selection)?;
    Ok(())
}
