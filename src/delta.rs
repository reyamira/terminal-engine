//! Consumer-owned screen baselines. Deltas borrow the current frame, not a copy.
//!
//! Apply row operations against the previous frame simultaneously, then discard
//! rows outside the new viewport and overscan range. Replace all frame metadata
//! from `metadata`. `placements: None` keeps the previous placement list;
//! `Some([])` clears it. A delta with `base: None` replaces the complete frame.
//! Consumers must reject a nonmatching `base` token and request a reset.

mod capture;

use crate::{
    SessionId,
    model::{Cursor, FrameRow, ImagePlacement},
};
use libghostty_vt::render::RowId;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Identifies one renderer incarnation, not merely the session it observes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FrameIdentity {
    Session { id: SessionId },
    View { id: SessionId, source: SessionId },
}

/// Delivery identity independent of terminal revisions and other consumers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameDeltaToken {
    pub observer: SessionId,
    pub sequence: u64,
}

/// Complete non-row state, including image resource invalidation generations.
#[derive(Debug, Serialize)]
pub struct FrameDeltaMetadata<'a> {
    pub columns: u32,
    pub rows: u32,
    pub revision: u64,
    pub foreground: u32,
    pub background: u32,
    pub cursor: &'a Cursor,
    pub synchronized_output: bool,
    pub mouse_shape: &'a str,
    pub preedit: &'a str,
    pub overscan_above: u16,
    pub overscan_below: u16,
    pub image_screen: u64,
    pub image_storage_generation: u64,
    pub image_placements_generation: u64,
}

/// One row operation. Coordinates include negative overscan positions.
#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FrameRowDelta<'a> {
    /// Replace the entire row, including every cell and its display attributes.
    /// `previous_y` identifies the same native row in the previous frame, if any.
    Replace {
        previous_y: Option<i32>,
        row: &'a FrameRow,
    },
    /// Move an unchanged row from the previous frame. Update its `viewport_y`
    /// and set `index` to `Some(to_y)` inside the viewport, or `None` outside.
    Reuse { from_y: i32, to_y: i32 },
    // Insertions and deletions need no separate operations: replacements and
    // moves fill the new capture, and rows outside that capture are discarded.
}

/// A serializable frame update. No frame, cell text, or image pixels are cloned.
///
/// Unmentioned positions retain their previous rows. On reset, every captured
/// row and the complete placement list are present. Image pixels remain separate;
/// fetch them with `with_image`, using the metadata generations for invalidation.
#[derive(Debug, Serialize)]
pub struct FrameDelta<'a> {
    pub identity: FrameIdentity,
    pub base: Option<FrameDeltaToken>,
    pub token: FrameDeltaToken,
    pub metadata: FrameDeltaMetadata<'a>,
    pub rows: Vec<FrameRowDelta<'a>>,
    pub placements: Option<&'a [ImagePlacement]>,
}

impl FrameDelta<'_> {
    pub fn is_reset(&self) -> bool {
        self.base.is_none()
    }
}

#[derive(Clone, Copy, Debug)]
struct RowStamp {
    viewport_y: i32,
    revision: u64,
    wrapped: bool,
    cells: usize,
    selection: Option<(usize, usize)>,
    seen: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CaptureShape {
    columns: u32,
    rows: u32,
    above: u16,
    below: u16,
    screen: u64,
}

/// A separate instance belongs to each consumer, even when consumers share a
/// Session or View. Storage is O(captured rows + placements), without cell contents.
///
/// Capturing advances this baseline. If delivery fails, call `reset` before the
/// next capture. For a remote consumer, call `resume_from` with its last applied
/// token before capturing; missing, stale, or foreign tokens force a full reset.
#[derive(Debug)]
pub struct FrameDeltaCursor {
    observer: SessionId,
    sequence: u64,
    token: Option<FrameDeltaToken>,
    identity: Option<FrameIdentity>,
    shape: Option<CaptureShape>,
    revision: u64,
    image_generations: (u64, u64),
    rows: HashMap<RowId, RowStamp>,
    // Projected geometry can change independently of the image resource.
    placements: Vec<ImagePlacement>,
}

impl Default for FrameDeltaCursor {
    fn default() -> Self {
        Self {
            observer: SessionId(uuid::Uuid::new_v4()),
            sequence: 0,
            token: None,
            identity: None,
            shape: None,
            revision: 0,
            image_generations: (0, 0),
            rows: HashMap::new(),
            placements: Vec::new(),
        }
    }
}

impl FrameDeltaCursor {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn token(&self) -> Option<FrameDeltaToken> {
        self.token
    }

    /// Forget the baseline, keeping allocated row-index storage for reuse.
    pub fn reset(&mut self) {
        self.token = None;
        self.identity = None;
        self.shape = None;
        self.rows.clear();
        self.placements.clear();
    }

    /// Validate a consumer's last applied token. Returns false after resetting
    /// a missing or mismatched baseline. The next capture then includes all rows.
    pub fn resume_from(&mut self, token: Option<FrameDeltaToken>) -> bool {
        if token == self.token {
            true
        } else {
            self.reset();
            false
        }
    }
}

#[cfg(test)]
mod tests;
