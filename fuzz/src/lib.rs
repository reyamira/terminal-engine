//! On-demand public-API properties. No PTYs, network or untrusted native restoration.
use std::time::Duration;
use terminal_engine::{ReplyPolicy, Session, SessionOptions, interchange, recording};

pub const MAX_INPUT: usize = 16 * 1024;
pub const MAX_OUTPUT: usize = 2048;

pub fn options() -> SessionOptions {
    SessionOptions {
        columns: 32,
        rows: 8,
        cell_width: 8,
        cell_height: 16,
        reply_policy: ReplyPolicy::Disabled,
        image_storage_limit: 0,
        scrollback_max_bytes: Some(16 * 1024),
        scrollback_max_lines: Some(32),
        event_retention: Some(32),
        clipboard_read: false,
        clipboard_write: false,
        image_file_access: false,
        image_temp_file_access: false,
        image_shared_memory_access: false,
        ..Default::default()
    }
}

pub fn limits() -> interchange::Limits {
    interchange::Limits {
        max_bytes: 64 * 1024,
        max_columns: 64,
        max_rows: 32,
        max_cells: 2048,
        max_events: 64,
        max_commands: 32,
        max_timeline_entries: 32,
        max_images: 0,
        max_image_bytes: 0,
        max_image_placements: 0,
        max_annotations: 32,
        max_metadata_entries: 16,
        max_duration: Duration::from_secs(60),
    }
}

pub fn size() -> recording::Size {
    let options = options();
    recording::Size {
        columns: options.columns,
        rows: options.rows,
        cell_width: options.cell_width,
        cell_height: options.cell_height,
    }
}

// Compare consumer-visible state, not per-instance row identities or revisions.
pub fn visible(session: &mut Session) -> serde_json::Value {
    let frame = session.frame().expect("bounded terminal frame");
    serde_json::json!({
        "columns": frame.columns, "rows": frame.rows,
        "foreground": frame.foreground, "background": frame.background,
        "cursor": frame.cursor,
        "lines": frame.lines.iter().map(|line| (&line.cells, line.wrapped)).collect::<Vec<_>>()
    })
}

pub fn portable(data: &[u8]) -> interchange::Recording {
    use recording::{Event, RecordedEvent};
    let data = &data[..data.len().min(MAX_OUTPUT)];
    let mut events = vec![RecordedEvent {
        at: Duration::ZERO,
        kind: Event::Started,
    }];
    for (index, bytes) in data.chunks(128).enumerate() {
        let at = Duration::from_millis(index as u64 + 1);
        events.push(RecordedEvent {
            at,
            kind: Event::Output {
                bytes: bytes.to_vec(),
            },
        });
        if let Some(&byte) = bytes.first() {
            events.push(RecordedEvent {
                at,
                kind: Event::Resize {
                    size: recording::Size {
                        columns: 16 + u32::from(byte % 32),
                        ..size()
                    },
                },
            });
        }
    }
    events.push(RecordedEvent {
        at: Duration::from_millis(20),
        kind: Event::Exited { code: 7 },
    });
    events.push(RecordedEvent {
        at: Duration::from_millis(21),
        kind: Event::Stopped,
    });
    interchange::Recording {
        initial_size: size(),
        initial_ansi: String::new(),
        events,
        native_initial: None,
        retention_stop: None,
    }
}

pub fn roundtrip<T>(bytes: &[u8])
where
    T: serde::de::DeserializeOwned + serde::Serialize,
{
    if let Ok(value) = serde_json::from_slice::<T>(bytes) {
        let encoded = serde_json::to_vec(&value).expect("serialize decoded protocol value");
        let decoded: T =
            serde_json::from_slice(&encoded).expect("decode serialized protocol value");
        assert_eq!(
            serde_json::to_value(value).unwrap(),
            serde_json::to_value(decoded).unwrap()
        );
    }
}
