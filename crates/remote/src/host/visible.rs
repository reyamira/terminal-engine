use super::*;
use std::io::Write;
use terminal_engine::{ReplyPolicy, SemanticCapture, Session};

#[cfg(test)]
mod tests;

impl<S: HostedSessions> HostOwner<S> {
    pub(super) fn visible_sync(&self, session: SessionId) -> Result<Update> {
        let journal = self.attachments.state(session).unwrap().borrow();
        let source = self
            .scheduler
            .session(session)
            .expect("attached session exists");
        let info = source.info();
        // A new view starts at the active screen's bottom, not the owner's
        // scrollback viewport. Only visible cell text crosses this boundary.
        let mut view = source.view()?;
        let frame = view.frame()?;
        let mut visible = Session::replay({
            let mut options: SessionOptions = Default::default();
            options.columns = info.columns;
            options.rows = info.rows;
            options.cell_width = info.cell_width;
            options.cell_height = info.cell_height;
            options.reply_policy = ReplyPolicy::Disabled;
            options.semantic_capture = SemanticCapture::Disabled;
            options.scrollback_max_lines = Some(0);
            options.scrollback_max_bytes = Some(0);
            options.event_retention = Some(0);
            options.image_storage_limit = 0;
            options
        })?;
        let mut safe = Vec::new();
        for (row, line) in frame.lines.iter().enumerate() {
            safe.clear();
            write!(&mut safe, "\x1b[{};1H", row + 1).expect("write to buffer");
            let mut cells = line.cells.iter();
            while let Some(cell) = cells.next() {
                if cell.invisible || cell.image_placeholder || cell.width == 0 {
                    safe.push(b' ');
                    if cell.width == 2 {
                        safe.push(b' ');
                    }
                } else {
                    for character in cell.text.chars().filter(|c| !c.is_control()) {
                        let mut bytes = [0; 4];
                        safe.extend_from_slice(character.encode_utf8(&mut bytes).as_bytes());
                    }
                }
                // Wide text or its replacement already occupies the tail.
                // A standalone spacer head still occupies one blank cell.
                if cell.width == 2 {
                    cells.next();
                }
            }
            visible.feed(&safe)?;
        }
        let mut metadata = persistence::Metadata::capture(&visible, 0);
        metadata.source_session_id = session;
        let snapshot = visible.snapshot()?;
        let mut options = persistence::Options::default();
        options.max_incremental_depth = 0;
        options.limits.max_envelope_bytes = MAX_CHECKPOINT;
        let checkpoint =
            persistence::Checkpoint::encode(&snapshot, metadata, None, &options).map_err(remote)?;
        Ok(Update {
            cursor: Cursor {
                session,
                sequence: journal.sequence | journal::PROJECTED_SEQUENCE,
            },
            change: Change::Full(checkpoint.into_bytes()),
            exit_code: journal.exit_code,
            exited: journal.exited,
            drained: journal.drained,
        })
    }
}
