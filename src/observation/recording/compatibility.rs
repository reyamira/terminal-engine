use super::*;
use crate::{SessionMode, SessionOptions};

const RECORDING: &[u8] = include_bytes!("../../../tests/fixtures/persistence/0.8.0/recording.json");
const JOURNAL: &[u8] = include_bytes!("../../../tests/fixtures/persistence/0.8.0/journal.bin");

fn fixture(name: &str, bundled: &'static [u8]) -> std::borrow::Cow<'static, [u8]> {
    match std::env::var_os("TERMINAL_ENGINE_RELEASE_FIXTURES") {
        Some(directory) => std::fs::read(std::path::Path::new(&directory).join(name))
            .expect("published fixture")
            .into(),
        None => bundled.into(),
    }
}

fn replay(recording: Recording, text: &str) {
    assert!(recording.events().iter().any(|event| {
        matches!(&event.kind, Event::Input { bytes } if bytes == b"\xff\0private\r")
    }));
    let pending_extension = recording
        .checkpoints()
        .iter()
        .find(|checkpoint| {
            checkpoint.continuation().is_some_and(|state| {
                serde_json::to_value(state).unwrap()["pending_extension"]
                    .as_array()
                    .is_some_and(|bytes| !bytes.is_empty())
            })
        })
        .map(|checkpoint| {
            (
                checkpoint.position(),
                recording.events()[checkpoint.event_index()].at,
            )
        });
    let mut playback = Playback::new(recording, SessionOptions::default()).unwrap();
    assert_eq!(playback.session().mode(), SessionMode::Replay);
    playback.play();
    playback.advance(Duration::MAX).unwrap();
    assert_eq!(playback.session().read("screen", "plain").unwrap(), text);
    assert_eq!(playback.exit_code(), Some(7));
    assert_eq!(
        (
            playback.session().info().columns,
            playback.session().info().rows
        ),
        (30, 5)
    );
    playback.seek(Duration::ZERO).unwrap();
    assert_eq!(playback.exit_code(), None);
    playback.seek(Duration::MAX).unwrap();
    assert_eq!(playback.session().read("screen", "plain").unwrap(), text);
    assert_eq!(playback.exit_code(), Some(7));
    if let Some((at, completed_at)) = pending_extension {
        playback.seek(at).unwrap();
        assert!(playback.session().intelligence().agent.is_none());
        playback.play();
        playback.advance(completed_at - at).unwrap();
        assert_eq!(
            playback.session().intelligence().agent.unwrap().code_agent,
            "codex"
        );
    }
}

#[test]
fn released_0_8_recording_replays_seeks_and_roundtrips_without_sending_input() {
    let bytes = fixture("recording.json", RECORDING);
    let recording = Recording::from_json(&bytes).unwrap();
    let rewritten = recording.to_json().unwrap();
    replay(
        Recording::from_json(&rewritten).unwrap(),
        "recorded 0.8 RED",
    );

    // Trusted native asciicast export/import is an explicit migration path.
    // Standard ANSI export cannot preserve the unfinished initial CSI sequence.
    let native = recording
        .to_asciicast_with_options(AsciicastExportOptions {
            include_native_snapshot: true,
            ..AsciicastExportOptions::default()
        })
        .unwrap();
    assert!(!native.contains("private"));
    let imported = Recording::from_asciicast_with_options(
        native.as_bytes(),
        SessionOptions::default(),
        AsciicastImportOptions {
            trust_native_snapshot: true,
            ..AsciicastImportOptions::default()
        },
    )
    .unwrap();
    let mut playback = Playback::new(imported, SessionOptions::default()).unwrap();
    playback.seek(Duration::MAX).unwrap();
    assert_eq!(
        playback.session().read("screen", "plain").unwrap(),
        "recorded 0.8 RED"
    );
    assert_eq!(playback.exit_code(), Some(7));
}

#[test]
fn released_0_8_recording_rejects_unknown_versions_and_damaged_state() {
    let bytes = fixture("recording.json", RECORDING);
    let original: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    for mutate in [
        |value: &mut serde_json::Value| value["version"] = u32::MAX.into(),
        |value: &mut serde_json::Value| {
            value["checkpoints"][0]["continuation"]["version"] = u32::MAX.into()
        },
        |value: &mut serde_json::Value| value["events"][1]["kind"]["type"] = "future_event".into(),
        |value: &mut serde_json::Value| value["checkpoints"][1]["event_index"] = 0.into(),
        |value: &mut serde_json::Value| value["checkpoints"][1]["snapshot"] = serde_json::json!([]),
    ] {
        let mut value = original.clone();
        mutate(&mut value);
        assert!(Recording::from_json(&serde_json::to_vec(&value).unwrap()).is_err());
    }
    assert!(Recording::from_json(&bytes[..bytes.len() - 1]).is_err());
    let mut value = original;
    value["checkpoints"][0]["snapshot"] = serde_json::json!([255]);
    let recording = Recording::from_json(&serde_json::to_vec(&value).unwrap()).unwrap();
    assert!(Playback::new(recording, SessionOptions::default()).is_err());
}

#[test]
fn legacy_prefix_still_checks_watermarks_after_continuation_metadata_begins() {
    let bytes = fixture("recording.json", RECORDING);
    let mut value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    value["checkpoints"][0]
        .as_object_mut()
        .unwrap()
        .remove("continuation");
    let migrated = Recording::from_json(&serde_json::to_vec(&value).unwrap()).unwrap();
    replay(migrated, "recorded 0.8 RED");
    let watermark = &mut value["checkpoints"][2]["continuation"]["applied_bytes"];
    *watermark = (watermark.as_u64().unwrap() + 1).into();
    assert!(Recording::from_json(&serde_json::to_vec(&value).unwrap()).is_err());
}

fn journal_frames(journal: &[u8]) -> Vec<usize> {
    let mut frames = Vec::new();
    let mut offset = 8;
    while offset < journal.len() {
        frames.push(offset);
        let length = u32::from_le_bytes(journal[offset..offset + 4].try_into().unwrap()) as usize;
        offset += 4 + length;
    }
    assert_eq!(offset, journal.len());
    frames
}

fn rewrite_journal_frame(
    journal: &[u8],
    index: usize,
    change: impl FnOnce(&mut serde_json::Value),
) -> Vec<u8> {
    let frames = journal_frames(journal);
    let offset = frames[index];
    let end = frames.get(index + 1).copied().unwrap_or(journal.len());
    let mut value = serde_json::from_slice(&journal[offset + 4..end]).unwrap();
    change(&mut value);
    let payload = serde_json::to_vec(&value).unwrap();
    let mut bytes = journal[..offset].to_vec();
    bytes.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&payload);
    bytes.extend_from_slice(&journal[end..]);
    bytes
}

#[test]
fn released_0_8_journal_recovers_and_migrates_to_native_recording() {
    let journal = fixture("journal.bin", JOURNAL);
    let recovered = JournalRecovery::read(journal.as_ref(), JournalReadLimits::default()).unwrap();
    assert_eq!(recovered.status, RecoveryStatus::Complete);
    assert_eq!(recovered.valid_bytes, journal.len() as u64);
    assert!(
        recovered
            .side_events
            .iter()
            .any(|event| matches!(event.kind, JournalSideEventKind::InputOrigin { .. }))
    );
    assert!(
        recovered
            .side_events
            .iter()
            .any(|event| matches!(event.kind, JournalSideEventKind::Reply { .. }))
    );
    assert!(
        recovered
            .recording
            .events()
            .iter()
            .any(|event| matches!(&event.kind, Event::Marker { label } if label == "released-0.8"))
    );
    let migrated = recovered.recording.to_json().unwrap();
    replay(Recording::from_json(&migrated).unwrap(), "journal 0.8 RED");
}

#[test]
fn released_0_8_journal_only_discards_incomplete_final_frames() {
    let journal = fixture("journal.bin", JOURNAL);
    let journal = journal.as_ref();
    let frames = journal_frames(journal);
    for &offset in &frames[1..] {
        let open = JournalRecovery::read(&journal[..offset], JournalReadLimits::default()).unwrap();
        assert_eq!(open.status, RecoveryStatus::Open);
        assert_eq!(open.valid_bytes, offset as u64);
        for cut in [offset + 1, offset + 4, offset + 5] {
            let recovered =
                JournalRecovery::read(&journal[..cut], JournalReadLimits::default()).unwrap();
            assert_eq!(recovered.status, RecoveryStatus::IncompleteTail);
            assert_eq!(recovered.valid_bytes, offset as u64);
        }
    }
    for bytes in [
        rewrite_journal_frame(journal, 0, |value| value["version"] = u32::MAX.into()),
        rewrite_journal_frame(journal, 0, |value| {
            value["checkpoint"]["continuation"]["version"] = u32::MAX.into()
        }),
        rewrite_journal_frame(journal, 1, |value| {
            value["event"]["type"] = "future_event".into()
        }),
    ] {
        assert!(JournalRecovery::read(bytes.as_slice(), JournalReadLimits::default()).is_err());
    }
    let mut corrupt = journal.to_vec();
    corrupt[frames[1] + 4] = 0xff;
    assert!(JournalRecovery::read(corrupt.as_slice(), JournalReadLimits::default()).is_err());
    let mut trailing = journal.to_vec();
    trailing.push(0);
    assert!(JournalRecovery::read(trailing.as_slice(), JournalReadLimits::default()).is_err());
}
