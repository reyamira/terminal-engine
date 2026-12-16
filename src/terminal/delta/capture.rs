use super::{
    CaptureShape, FrameDelta, FrameDeltaCursor, FrameDeltaMetadata, FrameDeltaToken, FrameIdentity,
    FrameRowDelta, RowStamp,
};
use crate::{Frame, FrameOptions, Result, Session, SessionId, View};

impl FrameDeltaCursor {
    pub(super) fn capture<'a>(
        &mut self,
        identity: FrameIdentity,
        frame: &'a Frame,
    ) -> FrameDelta<'a> {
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
                foreground: frame.foreground,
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
