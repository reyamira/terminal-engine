use super::*;
use terminal_engine::{ReplyPolicy, SemanticCapture, Session};

impl HostOwner {
    pub(super) fn visible_sync(&self, session: SessionId) -> Result<Update> {
        let journal = self.attachments.state(session).unwrap().borrow();
        let source = self
            .scheduler
            .session(session)
            .expect("attached session exists");
        let info = source.info();
        // Active screen, never the scrollback viewport. A new terminal drops
        // inactive screens, OSC metadata, images, pending escapes and history.
        let text = source.read("screen", "plain")?;
        let mut visible = Session::replay(SessionOptions {
            columns: info.columns,
            rows: info.rows,
            cell_width: info.cell_width,
            cell_height: info.cell_height,
            reply_policy: ReplyPolicy::Disabled,
            semantic_capture: SemanticCapture::Disabled,
            scrollback_max_lines: Some(0),
            scrollback_max_bytes: Some(0),
            event_retention: Some(0),
            image_storage_limit: 0,
            ..Default::default()
        })?;
        let mut safe = Vec::with_capacity(text.len());
        for character in text.chars() {
            if character == '\n' {
                safe.extend_from_slice(b"\r\n");
            } else if !character.is_control() {
                let mut bytes = [0; 4];
                safe.extend_from_slice(character.encode_utf8(&mut bytes).as_bytes());
            }
        }
        visible.feed(&safe)?;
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
                sequence: journal.sequence,
            },
            change: Change::Full(checkpoint.into_bytes()),
            exit_code: journal.exit_code,
            exited: journal.exited,
            drained: journal.drained,
        })
    }
}
