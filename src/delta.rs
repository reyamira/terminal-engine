//! Consumer-owned screen baselines. Deltas borrow the current frame, not a copy.
//!
//! Apply row operations against the previous frame simultaneously, then discard
//! rows outside the new viewport and overscan range. Replace all frame metadata
//! from `metadata`. `placements: None` keeps the previous placement list;
//! `Some([])` clears it. A delta with `base: None` replaces the complete frame.
//! Consumers must reject a nonmatching `base` token and request a reset.

use crate::{
    Result, Session, SessionId, View,
    model::{Cursor, Frame, FrameOptions, FrameRow, ImagePlacement},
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

    fn capture<'a>(&mut self, identity: FrameIdentity, frame: &'a Frame) -> FrameDelta<'a> {
        let shape = CaptureShape {
            columns: frame.columns,
            rows: frame.rows,
            above: frame.overscan_above,
            below: frame.overscan_below,
            screen: frame.image_screen,
        };
        if self.identity != Some(identity)
            || self.shape != Some(shape)
            || frame.revision < self.revision
        {
            self.reset();
        }
        if self.sequence == u64::MAX {
            self.reset();
            self.observer = SessionId(uuid::Uuid::new_v4());
            self.sequence = 0;
        }
        self.sequence += 1;
        let token = FrameDeltaToken {
            observer: self.observer,
            sequence: self.sequence,
        };
        let base = self.token;
        let mut rows = Vec::new();
        for row in frame.lines.iter().chain(&frame.overscan_lines) {
            let previous = row.id.and_then(|id| self.rows.get(&id)).copied();
            // The native renderer exposes one contiguous selection range per row.
            // Selection is display state and need not change the native row.
            let selection = row
                .cells
                .iter()
                .position(|cell| cell.selected)
                .map(|start| {
                    let end = row.cells.iter().rposition(|cell| cell.selected).unwrap();
                    (start, end)
                });
            // RowId denotes identity, not content. Native dirty flags are
            // conservative (including scrolling); revisions must also match.
            let unchanged = previous.is_some_and(|stamp| {
                stamp.revision == row.revision
                    && stamp.wrapped == row.wrapped
                    && stamp.cells == row.cells.len()
                    && stamp.selection == selection
            });
            if unchanged {
                let from_y = previous.unwrap().viewport_y;
                if from_y != row.viewport_y {
                    rows.push(FrameRowDelta::Reuse {
                        from_y,
                        to_y: row.viewport_y,
                    });
                }
            } else {
                rows.push(FrameRowDelta::Replace {
                    previous_y: previous.map(|stamp| stamp.viewport_y),
                    row,
                });
            }
            if let Some(id) = row.id {
                self.rows.insert(
                    id,
                    RowStamp {
                        viewport_y: row.viewport_y,
                        revision: row.revision,
                        wrapped: row.wrapped,
                        cells: row.cells.len(),
                        selection,
                        seen: self.sequence,
                    },
                );
            }
        }
        self.rows.retain(|_, stamp| stamp.seen == self.sequence);
        let image_generations = (
            frame.image_storage_generation,
            frame.image_placements_generation,
        );
        let placements_changed = base.is_none()
            || self.image_generations != image_generations
            || self.placements != frame.placements;
        let placements = placements_changed.then_some(frame.placements.as_slice());
        if placements_changed {
            self.placements.clone_from(&frame.placements);
        }
        self.token = Some(token);
        self.identity = Some(identity);
        self.shape = Some(shape);
        self.revision = frame.revision;
        self.image_generations = image_generations;
        FrameDelta {
            identity,
            base,
            token,
            metadata: FrameDeltaMetadata {
                columns: frame.columns,
                rows: frame.rows,
                revision: frame.revision,
                background: frame.background,
                cursor: &frame.cursor,
                synchronized_output: frame.synchronized_output,
                mouse_shape: frame.mouse_shape,
                preedit: &frame.preedit,
                overscan_above: frame.overscan_above,
                overscan_below: frame.overscan_below,
                image_screen: frame.image_screen,
                image_storage_generation: frame.image_storage_generation,
                image_placements_generation: frame.image_placements_generation,
            },
            rows,
            placements,
        }
    }
}

impl Session {
    pub fn frame_delta<'a>(&'a mut self, cursor: &mut FrameDeltaCursor) -> Result<FrameDelta<'a>> {
        self.frame_delta_with_options(cursor, FrameOptions::default())
    }

    pub fn frame_delta_with_options<'a>(
        &'a mut self,
        cursor: &mut FrameDeltaCursor,
        options: FrameOptions,
    ) -> Result<FrameDelta<'a>> {
        let identity = FrameIdentity::Session { id: self.id() };
        Ok(cursor.capture(identity, self.frame_with_options(options)?))
    }
}

impl View {
    pub fn frame_delta<'a>(&'a mut self, cursor: &mut FrameDeltaCursor) -> Result<FrameDelta<'a>> {
        self.frame_delta_with_options(cursor, FrameOptions::default())
    }

    pub fn frame_delta_with_options<'a>(
        &'a mut self,
        cursor: &mut FrameDeltaCursor,
        options: FrameOptions,
    ) -> Result<FrameDelta<'a>> {
        let identity = FrameIdentity::View {
            id: self.id(),
            source: self.source_id(),
        };
        Ok(cursor.capture(identity, self.frame_with_options(options)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ScrollNavigation, SelectionInput, SessionOptions};
    use serde_json::{Value, json};
    use std::collections::BTreeMap;

    fn session(columns: u32, rows: u32) -> Session {
        Session::replay(SessionOptions {
            columns,
            rows,
            cell_width: 1,
            cell_height: 1,
            ..SessionOptions::default()
        })
        .unwrap()
    }

    // Deliberately reconstruct only from the wire representation. In particular,
    // native RowId values are never inspected or interpreted by this consumer.
    fn apply(previous: &mut Option<Value>, delta: FrameDelta<'_>) {
        let delta = serde_json::to_value(delta).unwrap();
        let mut rows = BTreeMap::new();
        if !delta["base"].is_null() {
            let old = previous.as_ref().expect("increment without a baseline");
            for row in old["lines"]
                .as_array()
                .unwrap()
                .iter()
                .chain(old["overscan_lines"].as_array().unwrap())
            {
                rows.insert(row["viewport_y"].as_i64().unwrap(), row.clone());
            }
        }
        let old_rows = rows.clone();
        let metadata = delta["metadata"].as_object().unwrap();
        let height = metadata["rows"].as_i64().unwrap();
        for change in delta["rows"].as_array().unwrap() {
            match change["kind"].as_str().unwrap() {
                "replace" => {
                    let row = &change["row"];
                    rows.insert(row["viewport_y"].as_i64().unwrap(), row.clone());
                }
                "reuse" => {
                    let from = change["from_y"].as_i64().unwrap();
                    let to = change["to_y"].as_i64().unwrap();
                    let mut row = old_rows[&from].clone();
                    row["viewport_y"] = json!(to);
                    row["index"] = if (0..height).contains(&to) {
                        json!(to)
                    } else {
                        Value::Null
                    };
                    rows.insert(to, row);
                }
                kind => panic!("unexpected row operation {kind}"),
            }
        }
        let above = metadata["overscan_above"].as_i64().unwrap();
        let below = metadata["overscan_below"].as_i64().unwrap();
        let mut frame = Value::Object(metadata.clone());
        frame["lines"] = Value::Array(
            (0..height)
                .map(|y| rows.remove(&y).expect("missing viewport row"))
                .collect(),
        );
        frame["overscan_lines"] = Value::Array(
            (-above..0)
                .chain(height..height + below)
                .map(|y| rows.remove(&y).expect("missing overscan row"))
                .collect(),
        );
        frame["placements"] = if delta["placements"].is_null() {
            previous.as_ref().unwrap()["placements"].clone()
        } else {
            delta["placements"].clone()
        };
        *previous = Some(frame);
    }

    fn assert_session_frame(session: &mut Session, reconstructed: &Option<Value>) {
        assert_eq!(
            reconstructed.as_ref().unwrap(),
            &serde_json::to_value(session.frame().unwrap()).unwrap()
        );
    }

    #[test]
    fn reconstructs_cells_cursor_and_metadata() {
        let mut session = session(12, 3);
        let mut cursor = FrameDeltaCursor::new();
        let mut reconstructed = None;
        apply(
            &mut reconstructed,
            session.frame_delta(&mut cursor).unwrap(),
        );
        assert_session_frame(&mut session, &reconstructed);

        session
            .feed("A界e\u{301}\x1b[31mR\x1b[0m".as_bytes())
            .unwrap();
        session.set_preedit("composition").unwrap();
        apply(
            &mut reconstructed,
            session.frame_delta(&mut cursor).unwrap(),
        );
        assert_session_frame(&mut session, &reconstructed);

        session.feed(b"\x1b[2;3H\x1b[?25l").unwrap();
        apply(
            &mut reconstructed,
            session.frame_delta(&mut cursor).unwrap(),
        );
        assert_session_frame(&mut session, &reconstructed);
        let unchanged = session.frame_delta(&mut cursor).unwrap();
        assert!(unchanged.rows.is_empty());
        assert!(unchanged.placements.is_none());
        apply(&mut reconstructed, unchanged);
        assert_session_frame(&mut session, &reconstructed);
    }

    #[test]
    fn scroll_and_overscan_reconstruct_without_row_identity_aliases() {
        let mut session = session(8, 3);
        session
            .feed(b"zero\r\none\r\ntwo\r\nthree\r\nfour\r\nfive\r\nsix")
            .unwrap();
        let mut cursor = FrameDeltaCursor::new();
        let mut reconstructed = None;
        let options = FrameOptions {
            overscan_above: 2,
            overscan_below: 2,
        };
        for navigation in [
            ScrollNavigation::Bottom,
            ScrollNavigation::Top,
            ScrollNavigation::Row { row: 2 },
            ScrollNavigation::Bottom,
        ] {
            session.scroll(navigation).unwrap();
            let delta = session
                .frame_delta_with_options(&mut cursor, options)
                .unwrap();
            apply(&mut reconstructed, delta);
            assert_eq!(
                reconstructed.as_ref().unwrap(),
                &serde_json::to_value(session.frame_with_options(options).unwrap()).unwrap()
            );
        }
        // Changing captured overscan at the same terminal revision is a reset.
        let delta = session.frame_delta(&mut cursor).unwrap();
        assert!(delta.is_reset());
        apply(&mut reconstructed, delta);
        assert_session_frame(&mut session, &reconstructed);
    }

    #[test]
    fn reconstructs_reused_rows_selection_and_cursor_at_the_same_revision() {
        let mut session = session(2, 2);
        let identity = FrameIdentity::Session { id: session.id() };
        let source = session.frame().unwrap();
        let mut frame = Frame {
            columns: 2,
            rows: 2,
            lines: source
                .lines
                .iter()
                .map(|row| FrameRow {
                    index: row.index,
                    viewport_y: row.viewport_y,
                    id: row.id,
                    revision: row.revision,
                    cells: vec![crate::model::FrameCell::default()],
                    ..FrameRow::default()
                })
                .collect(),
            ..Frame::default()
        };
        let mut cursor = FrameDeltaCursor::new();
        let mut reconstructed = None;
        apply(&mut reconstructed, cursor.capture(identity, &frame));
        frame.lines.swap(0, 1);
        for (index, row) in frame.lines.iter_mut().enumerate() {
            row.index = Some(index as u32);
            row.viewport_y = index as i32;
        }
        let delta = cursor.capture(identity, &frame);
        assert_eq!(delta.rows.len(), 2);
        assert!(
            delta
                .rows
                .iter()
                .all(|row| matches!(row, FrameRowDelta::Reuse { .. }))
        );
        apply(&mut reconstructed, delta);
        assert_eq!(
            reconstructed.as_ref().unwrap(),
            &serde_json::to_value(&frame).unwrap()
        );

        let revision = frame.revision;
        frame.lines[0].cells[0].selected = true;
        let delta = cursor.capture(identity, &frame);
        assert_eq!(delta.rows.len(), 1);
        assert!(matches!(
            delta.rows[0],
            FrameRowDelta::Replace {
                previous_y: Some(0),
                ..
            }
        ));
        apply(&mut reconstructed, delta);
        assert_eq!(
            reconstructed.as_ref().unwrap(),
            &serde_json::to_value(&frame).unwrap()
        );

        frame.cursor = Cursor {
            column: 1,
            row: 1,
            visible: true,
            style: "bar",
            blink: true,
            color: Some(0x123456),
            password_input: true,
            wide_tail: true,
        };
        let delta = cursor.capture(identity, &frame);
        assert!(delta.rows.is_empty());
        assert!(delta.placements.is_none());
        apply(&mut reconstructed, delta);
        assert_eq!(
            reconstructed.as_ref().unwrap(),
            &serde_json::to_value(&frame).unwrap()
        );

        frame.lines[0].cells[0].selected = false;
        let delta = cursor.capture(identity, &frame);
        assert_eq!(delta.rows.len(), 1);
        apply(&mut reconstructed, delta);
        assert_eq!(frame.revision, revision);
        assert_eq!(
            reconstructed.as_ref().unwrap(),
            &serde_json::to_value(&frame).unwrap()
        );
    }

    #[test]
    fn resize_and_screen_changes_reset_the_baseline() {
        let mut session = session(8, 2);
        let mut cursor = FrameDeltaCursor::new();
        let mut reconstructed = None;
        apply(
            &mut reconstructed,
            session.frame_delta(&mut cursor).unwrap(),
        );
        session.resize(6, 3, 1, 1).unwrap();
        let delta = session.frame_delta(&mut cursor).unwrap();
        assert!(delta.is_reset());
        apply(&mut reconstructed, delta);
        assert_session_frame(&mut session, &reconstructed);
        session.feed(b"\x1b[?1049hnew screen").unwrap();
        let delta = session.frame_delta(&mut cursor).unwrap();
        assert!(delta.is_reset());
        apply(&mut reconstructed, delta);
        assert_session_frame(&mut session, &reconstructed);
    }

    #[test]
    fn independent_observers_and_view_rebinds_have_separate_baselines() {
        let mut owner = session(8, 2);
        let mut first = FrameDeltaCursor::new();
        let mut second = FrameDeltaCursor::new();
        let mut first_frame = None;
        let mut second_frame = None;
        apply(&mut first_frame, owner.frame_delta(&mut first).unwrap());
        apply(&mut second_frame, owner.frame_delta(&mut second).unwrap());
        assert_ne!(first.token(), second.token());
        owner.feed(b"first").unwrap();
        apply(&mut first_frame, owner.frame_delta(&mut first).unwrap());
        owner.feed(b"\r\nsecond").unwrap();
        apply(&mut second_frame, owner.frame_delta(&mut second).unwrap());
        assert_session_frame(&mut owner, &second_frame);
        apply(&mut first_frame, owner.frame_delta(&mut first).unwrap());
        assert_eq!(first_frame, second_frame);

        let mut view = owner.view().unwrap();
        let mut view_frame = None;
        apply(&mut view_frame, view.frame_delta(&mut first).unwrap());
        owner.feed(b"!").unwrap();
        apply(&mut view_frame, view.frame_delta(&mut first).unwrap());
        assert_eq!(
            view_frame.as_ref().unwrap(),
            &serde_json::to_value(view.frame().unwrap()).unwrap()
        );
        view.bind(&owner).unwrap();
        let rebound = view.frame_delta(&mut first).unwrap();
        assert!(rebound.is_reset());
        apply(&mut view_frame, rebound);
        assert_eq!(
            view_frame.as_ref().unwrap(),
            &serde_json::to_value(view.frame().unwrap()).unwrap()
        );
        let mut other_view = owner.view().unwrap();
        assert!(other_view.frame_delta(&mut first).unwrap().is_reset());
        let other_owner = session(8, 2);
        view.bind(&other_owner).unwrap();
        assert!(view.frame_delta(&mut first).unwrap().is_reset());
    }

    #[test]
    fn lost_or_foreign_delivery_tokens_force_a_complete_reset() {
        let mut session = session(8, 2);
        let mut cursor = FrameDeltaCursor::new();
        let mut reconstructed = None;
        apply(
            &mut reconstructed,
            session.frame_delta(&mut cursor).unwrap(),
        );
        let delivered = cursor.token();
        assert!(cursor.resume_from(delivered));
        session.feed(b"lost").unwrap();
        drop(session.frame_delta(&mut cursor).unwrap());
        assert!(!cursor.resume_from(delivered));
        let reset = session.frame_delta(&mut cursor).unwrap();
        assert!(reset.is_reset());
        apply(&mut reconstructed, reset);
        assert_session_frame(&mut session, &reconstructed);

        let mut other = FrameDeltaCursor::new();
        drop(session.frame_delta(&mut other).unwrap());
        assert!(!cursor.resume_from(other.token()));
        assert!(session.frame_delta(&mut cursor).unwrap().is_reset());
        assert!(!cursor.resume_from(None));
        assert!(session.frame_delta(&mut cursor).unwrap().is_reset());
    }

    #[test]
    fn placement_removal_and_storage_changes_reconstruct() {
        let owner = session(1, 1);
        let identity = FrameIdentity::Session { id: owner.id() };
        let mut frame = Frame::default();
        let mut cursor = FrameDeltaCursor::new();
        let mut reconstructed = None;
        apply(&mut reconstructed, cursor.capture(identity, &frame));
        frame.placements.push(ImagePlacement {
            generation: 1,
            image_id: 1,
            placement_id: 1,
            layer: "above_text",
            z: 0,
            column: 0,
            row: 0,
            offset_x: 0,
            offset_y: 0,
            width: 1,
            height: 1,
            source_x: 0,
            source_y: 0,
            source_width: 1,
            source_height: 1,
        });
        frame.image_placements_generation += 1;
        apply(&mut reconstructed, cursor.capture(identity, &frame));
        // Viewport projection can change independently of storage generations.
        frame.placements[0].row = -1;
        frame.placements[0].height = 2;
        frame.placements[0].source_y = 1;
        let delta = cursor.capture(identity, &frame);
        assert!(delta.placements.is_some());
        apply(&mut reconstructed, delta);
        assert_eq!(
            reconstructed.as_ref().unwrap(),
            &serde_json::to_value(&frame).unwrap()
        );
        assert!(cursor.capture(identity, &frame).placements.is_none());
        frame.placements[0].generation += 1;
        let delta = cursor.capture(identity, &frame);
        assert!(delta.placements.is_some());
        apply(&mut reconstructed, delta);
        frame.placements.clear();
        let delta = cursor.capture(identity, &frame);
        assert!(
            delta
                .placements
                .is_some_and(|placements| placements.is_empty())
        );
        apply(&mut reconstructed, delta);
        frame.image_storage_generation += 1;
        let delta = cursor.capture(identity, &frame);
        assert!(
            delta
                .placements
                .is_some_and(|placements| placements.is_empty())
        );
        apply(&mut reconstructed, delta);
        assert_eq!(
            reconstructed.unwrap(),
            serde_json::to_value(&frame).unwrap()
        );
    }

    #[test]
    fn selection_ranges_rectangles_and_clearing_reconstruct() {
        let mut session = session(8, 3);
        session.feed(b"abcdef\r\nghijkl\r\nmnopqr").unwrap();
        let mut cursor = FrameDeltaCursor::new();
        let mut reconstructed = None;
        apply(
            &mut reconstructed,
            session.frame_delta(&mut cursor).unwrap(),
        );
        for (column, row, end_column, end_row, rectangle) in
            [(1, 0, 3, 1, false), (2, 0, 4, 2, true), (4, 1, 5, 1, false)]
        {
            session
                .select(SelectionInput {
                    kind: "range".into(),
                    column,
                    row,
                    end_column: Some(end_column),
                    end_row: Some(end_row),
                    rectangle,
                })
                .unwrap();
            let delta = session.frame_delta(&mut cursor).unwrap();
            assert!(!delta.is_reset());
            apply(&mut reconstructed, delta);
            assert_session_frame(&mut session, &reconstructed);
        }
        session.clear_selection().unwrap();
        apply(
            &mut reconstructed,
            session.frame_delta(&mut cursor).unwrap(),
        );
        assert_session_frame(&mut session, &reconstructed);
        assert!(
            session
                .frame()
                .unwrap()
                .lines
                .iter()
                .flat_map(|row| &row.cells)
                .all(|cell| !cell.selected)
        );
    }

    #[test]
    fn inserted_deleted_and_scrolled_rows_reconstruct() {
        let mut session = session(8, 4);
        session.feed(b"one\r\ntwo\r\nthree\r\nfour").unwrap();
        let mut cursor = FrameDeltaCursor::new();
        let mut reconstructed = None;
        apply(
            &mut reconstructed,
            session.frame_delta(&mut cursor).unwrap(),
        );
        for bytes in [
            b"\x1b[2;1H\x1b[L".as_slice(),
            b"\x1b[2;1H\x1b[M",
            b"\x1b[1S",
            b"\x1b[1T",
            b"\x1b[2;3r\x1b[2;1H\x1b[L",
            b"\x1b[2;1H\x1b[M\x1b[r",
            b"\x1b[4;1H\r\nfive\r\nsix",
        ] {
            session.feed(bytes).unwrap();
            let delta = session.frame_delta(&mut cursor).unwrap();
            assert!(!delta.is_reset());
            apply(&mut reconstructed, delta);
            assert_session_frame(&mut session, &reconstructed);
        }
        for navigation in [
            ScrollNavigation::Top,
            ScrollNavigation::Delta { delta: 1 },
            ScrollNavigation::Bottom,
        ] {
            session.scroll(navigation).unwrap();
            let delta = session.frame_delta(&mut cursor).unwrap();
            assert!(!delta.is_reset());
            apply(&mut reconstructed, delta);
            assert_session_frame(&mut session, &reconstructed);
        }
    }

    #[test]
    fn revision_rewind_and_sequence_rollover_reset_delivery_identity() {
        let owner = session(1, 1);
        let identity = FrameIdentity::Session { id: owner.id() };
        let mut frame = Frame {
            revision: 2,
            ..Frame::default()
        };
        let mut cursor = FrameDeltaCursor::new();
        let mut reconstructed = None;
        apply(&mut reconstructed, cursor.capture(identity, &frame));
        frame.revision = 1;
        let delta = cursor.capture(identity, &frame);
        assert!(delta.is_reset());
        apply(&mut reconstructed, delta);

        let old_token = cursor.token().unwrap();
        cursor.sequence = u64::MAX;
        let delta = cursor.capture(identity, &frame);
        assert!(delta.is_reset());
        assert_eq!(delta.token.sequence, 1);
        assert_ne!(delta.token.observer, old_token.observer);
        apply(&mut reconstructed, delta);
        assert_eq!(
            reconstructed.as_ref().unwrap(),
            &serde_json::to_value(&frame).unwrap()
        );
        assert!(!cursor.resume_from(Some(old_token)));
        assert!(cursor.capture(identity, &frame).is_reset());
    }
}
