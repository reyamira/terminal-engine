use super::*;
use crate::{SemanticCursor, SemanticSnapshot, SemanticUpdate};
use std::io::{self, Write};
use terminal_engine::Session;

// Leave room for the current snapshot and wire metadata below MAX_FRAME.
const MAX_TIMELINE_BYTES: usize = 4 * 1024 * 1024;

pub(super) fn update(
    source: &mut Session,
    session: SessionId,
    since: Option<SemanticCursor>,
) -> Result<SemanticUpdate> {
    update_with_budget(source, session, since, MAX_TIMELINE_BYTES)
}

fn update_with_budget(
    source: &mut Session,
    session: SessionId,
    since: Option<SemanticCursor>,
    byte_limit: usize,
) -> Result<SemanticUpdate> {
    let mut timeline =
        source.semantic_timeline_bounded(since.map_or(0, |cursor| cursor.revision), 0);
    if let Some(since) = since {
        let current = timeline.next_revision;
        let mut after = since.revision;
        let mut bytes = 0;
        while after < current && timeline.entries.len() < crate::MAX_SEMANTIC_ENTRIES {
            // Clone only candidates that can enter this page, not the entire retained window.
            let mut page = source.semantic_timeline_bounded(after, 1);
            let Some(entry) = page.entries.pop() else {
                after = page.next_revision;
                break;
            };
            let mut size = SerializedSize(0);
            serde_json::to_writer(&mut size, &entry).map_err(remote)?;
            if bytes + size.0 > byte_limit {
                if timeline.entries.is_empty() {
                    // An oversized observation is lost evidence, never a successful transition.
                    timeline.gap = true;
                    after = page.next_revision;
                }
                break;
            }
            bytes += size.0;
            after = page.next_revision;
            timeline.entries.push(entry);
        }
        timeline.next_revision = after;
    }
    let snapshot = (since.is_none() || timeline.gap).then(|| SemanticSnapshot {
        intelligence: source.activity_intelligence(),
        active_command_id: source.active_command().map(|command| command.id.0),
        commands: source
            .command_history()
            .commands()
            .map(terminal_engine::SemanticCommand::from)
            .collect(),
    });
    Ok(SemanticUpdate {
        cursor: SemanticCursor {
            session,
            revision: timeline.next_revision,
            enabled: timeline.enabled,
        },
        timeline,
        snapshot,
    })
}

struct SerializedSize(usize);

impl Write for SerializedSize {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 += bytes.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn byte_limited_pages_preserve_evidence_and_mark_oversized_observations() {
        let mut source = Session::replay(Default::default()).unwrap();
        source.set_semantic_timeline_capacity(8);
        source.feed(b"plain").unwrap();
        let session = source.id();
        let initial = update(&mut source, session, None).unwrap();
        source
            .feed(
                format!(
                    "\x1b]2;{}\x07\x1b]2;{}\x07",
                    "a".repeat(512),
                    "b".repeat(512)
                )
                .as_bytes(),
            )
            .unwrap();
        let retained = source.semantic_timeline(initial.cursor.revision);
        assert_eq!(retained.entries.len(), 2);
        let budget = serde_json::to_vec(&retained.entries[0]).unwrap().len();
        let first = update_with_budget(&mut source, session, Some(initial.cursor), budget).unwrap();
        assert_eq!(first.timeline.entries, retained.entries[..1]);
        assert!(!first.timeline.gap);
        let second = update_with_budget(&mut source, session, Some(first.cursor), budget).unwrap();
        assert_eq!(second.timeline.entries, retained.entries[1..]);
        let oversized = update_with_budget(&mut source, session, Some(initial.cursor), 1).unwrap();
        assert!(oversized.timeline.gap && oversized.timeline.entries.is_empty());
        assert!(oversized.snapshot.is_some());
        assert_eq!(oversized.cursor, first.cursor);
    }
}
