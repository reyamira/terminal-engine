use crate::{KeyInput, SearchResult, SessionId};

/// A host grant, never inferred from terminal output. Observer-only targets remain read-only.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum InputOwnership {
    #[default]
    ReadOnly,
    Owned,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
    Eight,
    Nine,
}
impl MouseButton {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Middle => "middle",
            Self::Right => "right",
            Self::Eight => "button_8",
            Self::Nine => "button_9",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerAction {
    Press(MouseButton),
    Move,
    Release(MouseButton),
}

/// Cell coordinates may lie outside the viewport during a captured drag.
/// Modifiers use the same bits as `MouseInput`; Alt selects rectangles.
#[derive(Clone, Copy, Debug)]
pub struct PointerEvent {
    pub action: PointerAction,
    pub column: i32,
    pub row: i32,
    pub column_fraction: f64,
    pub row_fraction: f64,
    pub modifiers: u32,
    /// A host multi-click hint in 1..=3. One also permits native click counting.
    pub click_count: u8,
    /// Explicit host override of application mouse reporting, usually Shift.
    pub force_selection: bool,
}

/// Positive deltas move down. The host converts physical wheel units to rows.
/// A dispatch accepts at most 256 rows. Split larger host gestures into events.
#[derive(Clone, Copy, Debug)]
pub struct ScrollEvent {
    pub delta: i32,
    pub column: u32,
    pub row: u32,
    pub modifiers: u32,
    pub force_local: bool,
}

/// Fractional cell deltas. Positive values move right and down.
/// Fractions accumulate per route and modifiers, never across authority changes.
/// Each axis accepts at most 256 cells per dispatch.
#[derive(Clone, Copy, Debug)]
pub struct ScrollAxesEvent {
    pub horizontal: f64,
    pub vertical: f64,
    pub column: u32,
    pub row: u32,
    pub modifiers: u32,
    pub force_local: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchDirection {
    Next,
    Previous,
}

/// Opaque, single-use clipboard exchange identity, scoped to one controller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PasteToken(pub(super) SessionId, pub(super) u64);

#[derive(Debug)]
#[non_exhaustive]
pub enum InteractionEvent {
    Keyboard(KeyInput),
    CommitText(String),
    Preedit(String),
    Focus(bool),
    Pointer(PointerEvent),
    Scroll(ScrollEvent),
    ScrollAxes(ScrollAxesEvent),
    Search(String),
    SearchNavigate(SearchDirection),
    ClearSelection,
    Copy,
    RequestPaste,
    /// Supply clipboard data only in response to `ReadClipboard`.
    ProvidePaste {
        token: PasteToken,
        bytes: Vec<u8>,
    },
    /// A host decision after examining `ReviewPaste`; never inferred from output.
    /// If bracketed mode changed, approval returns `ReviewPaste` with a fresh token instead.
    DecidePaste {
        token: PasteToken,
        accept: bool,
    },
    /// Only an explicit host activation event can produce a link intent.
    ActivateLink {
        column: u32,
        row: u32,
    },
    /// Deliver once at `next_deadline()`. Idle controllers need no timer.
    Deadline,
    Cancel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum IgnoreReason {
    ReadOnly,
    Unfocused,
    NoCapture,
    NoLink,
    NoSelection,
    StalePaste,
    NoDeadline,
}

/// Untrusted URI data plus its source identity. This is not permission to open it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkIntent {
    pub session_id: SessionId,
    pub uri: String,
}

/// No variant accesses a platform clipboard or opens a URL.
#[derive(Debug)]
#[non_exhaustive]
pub enum InteractionEffect {
    None,
    InputSent,
    FocusChanged,
    PreeditChanged,
    Scrolled,
    SelectionChanged(String),
    SearchChanged(SearchResult),
    WriteClipboard(String),
    ReadClipboard(PasteToken),
    /// Metadata and a bounded ASCII-escaped preview, never permission to send input.
    #[non_exhaustive]
    ReviewPaste {
        token: PasteToken,
        byte_len: usize,
        /// At most 256 source bytes, escaped to ASCII for a safe host review label.
        preview: String,
        contains_line_breaks: bool,
        contains_controls: bool,
        bracketed: bool,
    },
    ActivateLink(LinkIntent),
    Ignored(IgnoreReason),
}
