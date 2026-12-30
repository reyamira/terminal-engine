use super::{
    RenderOptions, TextResources,
    scene::{Rectangle, Row, push_rectangle},
};
use crate::{Cursor, FrameCell, Result};
use qwertty_term_sprite::{Metrics, Sprite};
use std::{mem::size_of, time::Duration};
use web_time::Instant;

/// Cursor shapes supported by the native renderer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CursorShape {
    Block,
    Hollow,
    Bar,
    Underline,
    Lock,
}

/// Effective cursor appearance after focus, composition, and blink policy.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CursorRenderState {
    pub shape: Option<CursorShape>,
    focused: bool,
}

impl CursorRenderState {
    pub fn is_block(self) -> bool {
        self.shape == Some(CursorShape::Block)
    }

    pub(crate) fn colors(
        self,
        cursor: &Cursor,
        cell: Option<&FrameCell>,
        background: u32,
        options: &RenderOptions,
    ) -> (u32, u32) {
        // Captured colors already include inverse. Cursor colors deliberately
        // bypass selection, faint alpha, and minimum text contrast.
        let foreground = cell.map_or(0xe0e6f0, |cell| {
            cell.pre_faint_foreground.unwrap_or(cell.fg)
        });
        let background = cell.map_or(background, |cell| cell.bg);
        (
            cursor
                .color
                .unwrap_or_else(|| options.cursor_color.resolve(foreground, background)),
            options.cursor_text_color.resolve(foreground, background),
        )
    }

    pub(crate) fn opacity(self, options: &RenderOptions) -> u8 {
        if self.focused {
            options.appearance.cursor_alpha()
        } else {
            255
        }
    }

    pub(crate) fn rectangles(
        self,
        metrics: &Metrics,
        width: u32,
        emit: impl FnMut(u32, u32, u32, u32, u8),
    ) {
        if width == 0 || metrics.cell_height == 0 {
            return;
        }
        let sprite = match self.shape {
            Some(CursorShape::Block) => Sprite::CursorRect,
            Some(CursorShape::Hollow) => Sprite::CursorHollowRect,
            Some(CursorShape::Bar) => Sprite::CursorBar,
            Some(CursorShape::Underline) => Sprite::CursorUnderline,
            Some(CursorShape::Lock) | None => return,
        };
        let mut metrics = *metrics;
        metrics.cell_width = width;
        super::grid::sprite_rectangles(sprite, &metrics, emit);
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn paint(
        self,
        row: &mut Row,
        x: f32,
        y: f32,
        width: u32,
        fill: u32,
        background_luminance: f32,
        resources: &mut TextResources,
        options: &RenderOptions,
        budget: &mut usize,
    ) -> Result<()> {
        let opacity = self.opacity(options);
        if self.shape == Some(CursorShape::Lock) {
            // Ghostty uses the Nerd Font lock glyph, not a block substitution.
            let text = "\u{f023}";
            options.check_bytes(*budget, size_of::<super::scene::Text>())?;
            *budget += size_of::<super::scene::Text>();
            row.cursor_text = Some(super::scene::Text {
                buffer: resources.shape(
                    text,
                    &[(0, 0), (text.len(), (width / options.cell_width) as usize)],
                    false,
                    false,
                ),
                x,
                y,
                width: width as f32,
                color: fill,
                opacity,
                background_luminance,
            });
            return Ok(());
        }
        let x = if self.shape == Some(CursorShape::Bar) {
            (x - super::grid::bar_overhang(&resources.grid_metrics) as f32).max(0.0)
        } else {
            x
        };
        let mut error = None;
        self.rectangles(&resources.grid_metrics, width, |dx, dy, w, h, coverage| {
            if error.is_some() {
                return;
            }
            let rectangle = Rectangle {
                x: x + dx as f32,
                y: y + dy as f32,
                width: w as f32,
                height: h as f32,
                color: fill,
                opacity: (super::appearance::corrected_coverage(
                    f32::from(coverage) / 255.0,
                    super::appearance::luminance(fill) * f32::from(opacity) / 255.0,
                    background_luminance,
                ) * f32::from(opacity))
                .round() as u8,
            };
            if self.is_block() {
                if let Err(e) = options.check_bytes(*budget, size_of::<Rectangle>()) {
                    error = Some(e);
                } else {
                    *budget += size_of::<Rectangle>();
                    row.cursor = Some(rectangle);
                }
            } else if let Err(e) = push_rectangle(&mut row.decorations, rectangle, options, budget)
            {
                error = Some(e);
            }
        });
        error.map_or(Ok(()), Err)
    }
}

/// Caller-driven cursor clock. No timer thread or periodic polling is needed.
pub(crate) struct CursorPolicy {
    focused: bool,
    visible: bool,
    blink_visible: bool,
    blink_due: Option<Instant>,
    activity: Option<u64>,
    blinking: bool,
    state: CursorRenderState,
}

impl Default for CursorPolicy {
    fn default() -> Self {
        Self {
            focused: true,
            visible: true,
            blink_visible: true,
            blink_due: None,
            activity: None,
            blinking: false,
            state: CursorRenderState {
                shape: None,
                focused: true,
            },
        }
    }
}

impl CursorPolicy {
    const PHASE: Duration = Duration::from_millis(600);

    #[cfg(feature = "render-gpu")]
    pub(crate) fn focused(&self) -> bool {
        self.focused
    }

    pub(crate) fn render_state(&self) -> CursorRenderState {
        self.state
    }

    pub(crate) fn next_deadline(&self) -> Option<Instant> {
        self.blink_due
    }

    pub(crate) fn set_focused(&mut self, focused: bool, now: Instant) -> bool {
        if self.focused == focused {
            return false;
        }
        self.focused = focused;
        self.reset_blink(now);
        true
    }

    pub(crate) fn set_visible(&mut self, visible: bool, now: Instant) -> bool {
        if self.visible == visible {
            return false;
        }
        self.visible = visible;
        self.reset_blink(now);
        true
    }

    pub(crate) fn reset_blink(&mut self, now: Instant) {
        self.blink_visible = true;
        self.blink_due = (self.visible && self.focused && self.blinking).then(|| now + Self::PHASE);
    }

    /// `activity` must exclude image-animation ticks. IME paints its own cells.
    pub(crate) fn update(
        &mut self,
        cursor: &Cursor,
        preedit: bool,
        activity: u64,
        now: Instant,
        renderable: bool,
    ) -> bool {
        let blinking =
            renderable && !preedit && cursor.visible && !cursor.password_input && cursor.blink;
        self.blinking = blinking;
        if !blinking || !self.visible || !self.focused {
            self.blink_due = None;
            self.blink_visible = true;
        } else if self.activity != Some(activity) || self.blink_due.is_none() {
            self.reset_blink(now);
        } else if self.blink_due.is_some_and(|due| now >= due) {
            // Match native caller-driven phases: a late wake flips once and
            // starts a complete phase, rather than scheduling catch-up frames.
            self.blink_visible = !self.blink_visible;
            self.blink_due = Some(now + Self::PHASE);
        }
        self.activity = Some(activity);
        let shape = if !renderable || !self.visible || preedit {
            None
        } else if cursor.password_input {
            Some(CursorShape::Lock)
        } else if !cursor.visible {
            None
        } else if !self.focused {
            Some(CursorShape::Hollow)
        } else if cursor.blink && !self.blink_visible {
            None
        } else {
            Some(match cursor.style {
                "bar" => CursorShape::Bar,
                "underline" => CursorShape::Underline,
                "hollow" | "block_hollow" => CursorShape::Hollow,
                _ => CursorShape::Block,
            })
        };
        let state = CursorRenderState {
            shape,
            focused: self.focused,
        };
        let changed = self.state != state;
        self.state = state;
        changed
    }
}

macro_rules! cursor_controls {
    ($renderer:ty) => {
        impl $renderer {
            /// Set host focus independently of terminal focus-report input.
            pub fn set_focused(&mut self, focused: bool) {
                self.set_focused_at(focused, Instant::now());
            }

            /// Set focus using the host's monotonic render clock.
            pub fn set_focused_at(&mut self, focused: bool, now: Instant) {
                self.scene.cursor_policy.set_focused(focused, now);
            }

            /// Stop cursor drawing and deadlines while the host view is hidden.
            pub fn set_cursor_visible(&mut self, visible: bool) {
                self.set_cursor_visible_at(visible, Instant::now());
            }

            /// Set cursor visibility using the host's monotonic render clock.
            pub fn set_cursor_visible_at(&mut self, visible: bool, now: Instant) {
                self.scene.cursor_policy.set_visible(visible, now);
            }

            /// Restart the visible phase after host input without terminal output.
            pub fn reset_cursor_blink(&mut self, now: Instant) {
                self.scene.cursor_policy.reset_blink(now);
            }
        }
    };
}

#[cfg(feature = "render-cpu")]
cursor_controls!(crate::headless::Target);
#[cfg(feature = "render-gpu")]
cursor_controls!(crate::wgpu_renderer::GpuRenderer);

#[cfg(test)]
mod tests {
    use super::*;

    fn blinking_cursor() -> Cursor {
        Cursor {
            visible: true,
            blink: true,
            style: "bar",
            ..Cursor::default()
        }
    }

    #[test]
    fn deadlines_follow_activity_not_render_calls() {
        let now = Instant::now();
        let cursor = blinking_cursor();
        let mut policy = CursorPolicy::default();
        policy.update(&cursor, false, 1, now, true);
        assert_eq!(policy.render_state().shape, Some(CursorShape::Bar));
        assert_eq!(
            policy.next_deadline(),
            Some(now + Duration::from_millis(600))
        );
        assert!(!policy.update(&cursor, false, 1, now + Duration::from_millis(599), true));
        assert_eq!(
            policy.next_deadline(),
            Some(now + Duration::from_millis(600))
        );
        assert!(policy.update(&cursor, false, 1, now + Duration::from_millis(600), true));
        assert_eq!(policy.render_state().shape, None);
        assert_eq!(
            policy.next_deadline(),
            Some(now + Duration::from_millis(1200))
        );
        policy.update(&cursor, false, 2, now + Duration::from_millis(700), true);
        assert_eq!(policy.render_state().shape, Some(CursorShape::Bar));
        assert_eq!(
            policy.next_deadline(),
            Some(now + Duration::from_millis(1300))
        );
        policy.reset_blink(now + Duration::from_millis(800));
        assert_eq!(
            policy.next_deadline(),
            Some(now + Duration::from_millis(1400))
        );
    }

    #[test]
    fn inactive_and_composing_cursors_do_not_schedule_wakes() {
        let now = Instant::now();
        let mut cursor = blinking_cursor();
        let mut policy = CursorPolicy::default();
        policy.update(&cursor, false, 1, now, true);
        policy.set_focused(false, now);
        policy.update(&cursor, false, 1, now, true);
        assert_eq!(policy.render_state().shape, Some(CursorShape::Hollow));
        assert_eq!(policy.next_deadline(), None);
        policy.set_focused(true, now);
        policy.update(&cursor, true, 1, now, true);
        assert_eq!(policy.render_state().shape, None);
        assert_eq!(policy.next_deadline(), None);
        policy.update(&cursor, false, 1, now, false);
        assert_eq!(policy.next_deadline(), None);
        cursor.visible = false;
        cursor.password_input = true;
        policy.update(&cursor, false, 1, now, true);
        assert_eq!(policy.render_state().shape, Some(CursorShape::Lock));
        assert_eq!(policy.next_deadline(), None);
        policy.set_visible(false, now);
        policy.update(&cursor, false, 1, now, true);
        assert_eq!(policy.render_state().shape, None);
        assert_eq!(policy.next_deadline(), None);
    }

    #[test]
    fn late_wake_starts_one_complete_native_phase() {
        let now = Instant::now();
        let mut policy = CursorPolicy::default();
        policy.update(&blinking_cursor(), false, 1, now, true);
        let late = now + Duration::from_secs(4);
        policy.update(&blinking_cursor(), false, 1, late, true);
        assert_eq!(policy.render_state().shape, None);
        assert_eq!(
            policy.next_deadline(),
            Some(late + Duration::from_millis(600))
        );
    }

    #[test]
    fn cursor_colors_use_underlying_cell_before_faint_and_selection() {
        let options = RenderOptions::default();
        let cell = FrameCell {
            fg: 0x123456,
            pre_faint_foreground: Some(0xabcdef),
            bg: 0x765432,
            faint: true,
            selected: true,
            ..FrameCell::default()
        };
        let state = CursorRenderState {
            shape: Some(CursorShape::Block),
            focused: true,
        };
        let mut cursor = blinking_cursor();
        assert_eq!(
            state.colors(&cursor, Some(&cell), 0, &options),
            (0xabcdef, 0x765432)
        );
        cursor.color = Some(0x102030);
        assert_eq!(
            state.colors(&cursor, Some(&cell), 0, &options),
            (0x102030, 0x765432)
        );
        assert_eq!(
            state.colors(&cursor, None, 0x998877, &options),
            (0x102030, 0x998877)
        );
    }
}
