mod clipboard;
mod frame;
mod image_policy;
mod input;
mod search;
mod session;
mod theme;

pub(crate) use session::dimensions;

pub use clipboard::{
    ClipboardContent, ClipboardLocation, ClipboardProvider, ClipboardReadData, ClipboardReadError,
    ClipboardRepresentation, ClipboardWriteError,
};
pub use frame::{Cursor, Frame, FrameCell, FrameOptions, FrameRow, ImagePlacement, ImageResource};
pub use image_policy::{AdaptiveImageBudget, DEFAULT_IMAGE_STORAGE_LIMIT, ImagePolicy};
pub use input::{
    GestureInput, GestureOptions, InputCursor, InputModes, KeyAction, KeyInput, KeyboardOptions,
    KittyKeyboardFlags, MacosOptionAsAlt, MouseInput, PhysicalKey, ScrollNavigation,
    SelectionBehavior, SelectionInput, SelectionUnit, is_valid_key_text,
};
pub use search::{CellPosition, SearchMatch, SearchResult};
pub use session::{
    ClipboardPolicy, DEFAULT_CLIPBOARD_WRITE_MAX_BYTES, EventBatch, GraphicsCapabilities,
    ReadFormat, ReadScope, ReplyPolicy, SemanticCapture, SessionEvent, SessionId, SessionInfo,
    SessionOptions, TerminalIdentity, TerminalPolicy, validate_size,
};
pub use theme::{CursorDefaultStyle, CursorDefaults, Theme, ThemeReport};
