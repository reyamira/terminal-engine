//! Borrowed options from the active native semantic prompt callback.
use libghostty_vt_sys as ffi;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct RawMetadata {
    aid: ffi::String,
    redraw: i32,
    click_mode: i32,
    special_key: i32,
    click_events: i32,
}

unsafe extern "C" {
    fn ghostty_terminal_engine_semantic_metadata(
        terminal: ffi::Terminal,
        out: *mut RawMetadata,
    ) -> bool;
}

/// Parsed OSC 133 options. Values are meaningful only during the shell callback.
#[derive(Clone, Copy, Debug, Default)]
pub struct SemanticPromptMetadata<'a> {
    /// Application-supplied identifier, empty when absent. Not an authenticated identity.
    pub aid: &'a [u8],
    /// How much of the prompt the shell redraws.
    pub redraw: Option<PromptRedraw>,
    /// Cursor positioning strategy advertised by the line editor.
    pub click_mode: Option<PromptClickMode>,
    /// Whether the editor requests special-key handling for clicks.
    pub special_key: Option<bool>,
    /// Coordinate system for click reports, if requested.
    pub click_events: Option<PromptClickEvents>,
}

/// Shell redraw behavior reported by the prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptRedraw {
    /// Redraw the entire prompt.
    Full,
    /// Leave the prompt unchanged.
    None,
    /// Redraw only the final line.
    LastLine,
}

/// Line editor policy for moving the cursor to a clicked location.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptClickMode {
    /// Position within a single line.
    Line,
    /// Allow movement across lines.
    Multiple,
    /// Use conservative vertical movement.
    ConservativeVertical,
    /// Use smart vertical movement.
    SmartVertical,
}

/// Coordinate interpretation for prompt clicks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptClickEvents {
    /// Report an absolute position.
    Absolute,
    /// Report a relative displacement.
    Relative,
}

impl<'a> SemanticPromptMetadata<'a> {
    /// The caller binds the result to the active native semantic callback lifetime.
    pub(super) unsafe fn read(terminal: ffi::Terminal) -> Self {
        let mut raw = RawMetadata::default();
        // SAFETY: The terminal belongs to the active callback. Native code checks its scope.
        if !unsafe { ghostty_terminal_engine_semantic_metadata(terminal, &mut raw) } {
            return Self::default();
        }
        Self {
            // SAFETY: The parsed option remains valid for the native callback duration.
            aid: unsafe { raw.aid.to_bytes() },
            redraw: match raw.redraw {
                0 => Some(PromptRedraw::Full),
                1 => Some(PromptRedraw::None),
                2 => Some(PromptRedraw::LastLine),
                _ => None,
            },
            click_mode: match raw.click_mode {
                0 => Some(PromptClickMode::Line),
                1 => Some(PromptClickMode::Multiple),
                2 => Some(PromptClickMode::ConservativeVertical),
                3 => Some(PromptClickMode::SmartVertical),
                _ => None,
            },
            special_key: match raw.special_key {
                0 => Some(false),
                1 => Some(true),
                _ => None,
            },
            click_events: match raw.click_events {
                0 => Some(PromptClickEvents::Absolute),
                1 => Some(PromptClickEvents::Relative),
                _ => None,
            },
        }
    }
}
