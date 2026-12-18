use crate::interaction::{PointerAction, PointerEvent};
use winit::event::MouseScrollDelta;

/// Terminal viewport geometry in Winit physical pixels, not logical pixels.
/// Update it after resizing, font changes and scale-factor changes.
/// A zero cell or grid dimension disables pointer and wheel translation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WinitGeometry {
    /// Top-left corner of the terminal viewport within the window.
    pub origin: (u32, u32),
    /// Width and height of one terminal cell in physical pixels.
    pub cell: (u32, u32),
    /// Terminal columns and rows.
    pub grid: (u32, u32),
}

impl WinitGeometry {
    /// Convert window-relative physical pixels into signed fractional cells.
    /// Captured pointer movement can lie outside the viewport.
    pub fn cell_position(self, cursor: (f64, f64)) -> Option<(f64, f64)> {
        if self.cell.0 == 0
            || self.cell.1 == 0
            || self.grid.0 == 0
            || self.grid.1 == 0
            || !cursor.0.is_finite()
            || !cursor.1.is_finite()
        {
            return None;
        }
        Some((
            (cursor.0 - f64::from(self.origin.0)) / f64::from(self.cell.0),
            (cursor.1 - f64::from(self.origin.1)) / f64::from(self.cell.1),
        ))
    }

    /// The top and left edges are inside; the bottom and right edges are outside.
    pub fn contains(self, cursor: (f64, f64)) -> bool {
        self.cell_position(cursor).is_some_and(|(column, row)| {
            column >= 0.0
                && row >= 0.0
                && column < f64::from(self.grid.0)
                && row < f64::from(self.grid.1)
        })
    }

    pub(super) fn pointer(
        self,
        cursor: (f64, f64),
        action: PointerAction,
        modifiers: u32,
    ) -> Option<PointerEvent> {
        let (column, row) = self.cell_position(cursor)?;
        // Saturate the integral cell only. A negative captured coordinate keeps
        // its positive fraction, as required by the interaction API.
        Some(PointerEvent {
            action,
            column: column.floor() as i32,
            row: row.floor() as i32,
            column_fraction: column - column.floor(),
            row_fraction: row - row.floor(),
            modifiers,
            click_count: 1,
            force_selection: false,
        })
    }

    pub(super) fn wheel(self, delta: MouseScrollDelta) -> Option<(f64, f64)> {
        if self.cell.0 == 0 || self.cell.1 == 0 || self.grid.0 == 0 || self.grid.1 == 0 {
            return None;
        }
        let (horizontal, vertical) = match delta {
            MouseScrollDelta::LineDelta(x, y) => (-f64::from(x), -f64::from(y)),
            MouseScrollDelta::PixelDelta(position) => (
                -position.x / f64::from(self.cell.0),
                -position.y / f64::from(self.cell.1),
            ),
        };
        if !horizontal.is_finite() || !vertical.is_finite() {
            return None;
        }
        // Never expand one device event into an unbounded burst of writes.
        Some((
            horizontal.clamp(-256.0, 256.0),
            vertical.clamp(-256.0, 256.0),
        ))
    }
}
