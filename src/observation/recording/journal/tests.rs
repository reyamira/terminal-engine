use super::*;
use crate::{
    HostTransport, MouseInput, PtySize, Session, SessionMode, SessionOptions,
    recording::{Event, Playback},
};
use std::{
    cell::RefCell,
    io::{self, Write},
    rc::Rc,
    sync::Arc,
};
use web_time::Instant;

#[derive(Clone, Default)]
struct Buffer(Rc<RefCell<Vec<u8>>>);
impl Write for Buffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
impl HostTransport for Buffer {
    fn resize(&mut self, _: PtySize) -> io::Result<()> {
        Ok(())
    }
}
fn options() -> SessionOptions {
    SessionOptions {
        columns: 20,
        rows: 3,
        cell_width: 8,
        cell_height: 16,
        ..SessionOptions::default()
    }
}
fn pointer(action: &str) -> MouseInput {
    MouseInput {
        action: action.into(),
        button: "left".into(),
        column: 1,
        row: 1,
        column_fraction: 0.25,
        row_fraction: 0.75,
        modifiers: 0,
    }
}
fn read(bytes: &[u8]) -> JournalRecovery {
    JournalRecovery::read(bytes, JournalReadLimits::default()).unwrap()
}

#[test]
fn journal_roundtrip_preserves_continuation_origins_pointer_privacy_and_shared_replay() {
    for record_input in [false, true] {
        for record_replies in [false, true] {
            let host = Buffer::default();
            let bytes = Buffer::default();
            let mut source = Session::attach(options(), host.clone()).unwrap();
            source.feed(b"\x1b[3").unwrap();
            let handle = source
                .start_recording_to(
                    bytes.clone(),
                    JournalOptions {
                        record_input,
                        record_replies,
                        ..JournalOptions::default()
                    },
                )
                .unwrap();
            let observed = Rc::new(RefCell::new(Vec::new()));
            let observed_copy = observed.clone();
            let _subscription = source.observe_output(move |event| match event.data {
                crate::stream::Data::Output(output) => {
                    observed_copy.borrow_mut().extend_from_slice(output)
                }
                crate::stream::Data::Input(..)
                | crate::stream::Data::Reply(..)
                | crate::stream::Data::Pointer(..) => {
                    panic!("private event reached output observer")
                }
                _ => {}
            });
            // A queued timestamp before capture must not make replay time negative.
            source
                .feed_at(b"1m", Instant::now() - Duration::from_secs(1))
                .unwrap();
            source
                .feed_at(b"RED", Instant::now() + Duration::from_secs(1))
                .unwrap();
            source.resize(12, 4, 8, 16).unwrap();
            source.send(b"\xff\0secret").unwrap();
            source.feed(b"\x1b[6n\x1b[?1000h\x1b[?1006h").unwrap();
            source.mouse(pointer("press")).unwrap();
            source
                .mouse_batch([pointer("release"), pointer("press")])
                .unwrap();
            handle.marker("review point").unwrap();
            source.feed(b"\x1b]133;C\x07").unwrap();
            source.finish_attached(7).unwrap();
            source.tick().unwrap();
            source.stop_stream().unwrap();
            handle.check().unwrap();
            let recovered = read(&bytes.0.borrow());
            assert_eq!(recovered.status, RecoveryStatus::Complete);
            assert_eq!(recovered.valid_bytes, bytes.0.borrow().len() as u64);
            assert!(recovered.recording.events().iter().any(|event| matches!(
                &event.kind, Event::Marker { label } if label == "review point"
            )));
            let input: Vec<u8> = recovered
                .recording
                .events()
                .iter()
                .filter_map(|event| match &event.kind {
                    Event::Input { bytes } => Some(bytes.as_slice()),
                    _ => None,
                })
                .flatten()
                .copied()
                .collect();
            assert_eq!(input.starts_with(b"\xff\0secret"), record_input);
            assert_eq!(
                recovered
                    .side_events
                    .iter()
                    .any(|event| matches!(event.kind, JournalSideEventKind::Reply { .. })),
                record_replies
            );
            assert_eq!(
                recovered
                    .side_events
                    .iter()
                    .filter(|event| matches!(event.kind, JournalSideEventKind::Pointer { .. }))
                    .count(),
                if record_input { 3 } else { 0 }
            );
            if record_input {
                assert!(recovered.side_events.iter().any(|event| matches!(
                    event.kind,
                    JournalSideEventKind::InputOrigin {
                        origin: InputOrigin::Raw
                    }
                )));
                for event in &recovered.side_events {
                    if let JournalSideEventKind::Pointer { data } = &event.kind {
                        assert_eq!(data["column_fraction"], 0.25);
                        assert_eq!(data["row_fraction"], 0.75);
                    }
                    if let JournalSideEventKind::InputOrigin { .. } = event.kind {
                        assert!(matches!(
                            recovered.recording.events()[event.event_index].kind,
                            Event::Input { .. }
                        ));
                    }
                }
            } else {
                assert!(input.is_empty());
            }
            assert!(!observed.borrow().windows(6).any(|bytes| bytes == b"secret"));
            let shared = Arc::new(recovered.recording);
            let mut first = Playback::from_shared(shared.clone(), options()).unwrap();
            let mut second = Playback::from_shared(shared.clone(), options()).unwrap();
            assert!(Arc::ptr_eq(
                &first.shared_recording(),
                &second.shared_recording()
            ));
            first.seek(first.duration()).unwrap();
            assert_eq!(first.session().screen_text().unwrap(), "RED");
            assert_eq!(first.session().info().columns, 12);
            assert_eq!(first.exit_code(), Some(7));
            assert_eq!(first.session().mode(), SessionMode::Replay);
            assert!(first.session().active_command().is_none());
            let command = first.session().last_command().unwrap();
            assert_eq!(command.boundary, Some(crate::CommandBoundary::ProcessExit));
            assert_eq!(command.exit_code, None);
            assert!(first.session().last_completed_command().is_none());
            second.seek(Duration::ZERO).unwrap();
            assert_eq!(second.session().info().columns, 20);
            assert_eq!(second.exit_code(), None);
            assert_eq!(second.session().screen_text().unwrap(), "");
        }
    }
}

fn frames(bytes: &[u8]) -> Vec<(usize, usize)> {
    let mut result = Vec::new();
    let mut offset = MAGIC.len();
    while offset < bytes.len() {
        let length = u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap()) as usize;
        result.push((offset, offset + 4 + length));
        offset += 4 + length;
    }
    result
}
#[test]
fn incomplete_tail_recovers_only_complete_events_and_reader_bounds_precede_allocation() {
    let bytes = Buffer::default();
    let mut source = Session::replay(options()).unwrap();
    source
        .start_recording_to(bytes.clone(), JournalOptions::default())
        .unwrap();
    source.feed(b"A").unwrap();
    source.feed(b"B").unwrap();
    source.stop_stream().unwrap();
    let bytes = bytes.0.borrow();
    let boundaries = frames(&bytes);
    // Cut the second output, not the acquisition-complete frame for the first.
    let (start, end) = boundaries
        .iter()
        .copied()
        .skip(1)
        .filter(|&(start, end)| {
            let entry: serde_json::Value = serde_json::from_slice(&bytes[start + 4..end]).unwrap();
            entry["event"]["type"] == "output"
        })
        .nth(1)
        .unwrap();
    for cut in start..end {
        let recovered = read(&bytes[..cut]);
        assert_eq!(
            recovered.status,
            if cut == start {
                RecoveryStatus::Open
            } else {
                RecoveryStatus::IncompleteTail
            }
        );
        assert_eq!(recovered.valid_bytes, start as u64);
        let mut playback = Playback::new(recovered.recording, options()).unwrap();
        playback.seek(playback.duration()).unwrap();
        assert_eq!(playback.session().screen_text().unwrap(), "A");
    }
    assert_eq!(read(&bytes[..end]).status, RecoveryStatus::Open);
    let mut malicious = bytes[..boundaries[0].1].to_vec();
    malicious.extend_from_slice(&u32::MAX.to_le_bytes());
    assert!(JournalRecovery::read(&malicious[..], JournalReadLimits::default()).is_err());
    for limits in [
        JournalReadLimits {
            max_frame_bytes: 1,
            ..JournalReadLimits::default()
        },
        JournalReadLimits {
            max_total_bytes: bytes.len() as u64 - 1,
            ..JournalReadLimits::default()
        },
        JournalReadLimits {
            max_frames: 2,
            ..JournalReadLimits::default()
        },
    ] {
        assert!(JournalRecovery::read(&bytes[..], limits).is_err());
    }
    let mut malformed = bytes.to_vec();
    malformed[start + 4] = b'!';
    assert!(JournalRecovery::read(&malformed[..], JournalReadLimits::default()).is_err());
}

struct Failing {
    bytes: Buffer,
    remaining: Rc<RefCell<Option<usize>>>,
}
impl Write for Failing {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let mut remaining = self.remaining.borrow_mut();
        let count = match &mut *remaining {
            Some(0) => return Err(io::ErrorKind::BrokenPipe.into()),
            Some(left) => {
                let count = (*left).min(bytes.len());
                *left -= count;
                count
            }
            None => bytes.len(),
        };
        self.bytes.write(&bytes[..count])
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
#[test]
fn failed_incremental_write_keeps_prefix_and_never_retries_accepted_input() {
    // Include a clean frame boundary, each torn length prefix, and a torn payload.
    for writable_bytes in [0, 1, 2, 3, 4, 7] {
        let bytes = Buffer::default();
        let remaining = Rc::new(RefCell::new(None));
        let host = Buffer::default();
        let mut source = Session::attach(options(), host.clone()).unwrap();
        let handle = source
            .start_recording_to(
                Failing {
                    bytes: bytes.clone(),
                    remaining: remaining.clone(),
                },
                JournalOptions {
                    record_input: true,
                    ..JournalOptions::default()
                },
            )
            .unwrap();
        source.feed(b"prefix").unwrap();
        *remaining.borrow_mut() = Some(writable_bytes);
        assert!(source.send(b"secret").is_err());
        assert!(!source.is_streaming());
        assert!(handle.check().is_err());
        assert!(handle.marker("must not append").is_err());
        source.send(b"later").unwrap();
        assert_eq!(&*host.0.borrow(), b"secretlater");
        let recovered = read(&bytes.0.borrow());
        assert_eq!(
            recovered.status,
            if writable_bytes == 0 {
                RecoveryStatus::Open
            } else {
                RecoveryStatus::IncompleteTail
            }
        );
        assert!(
            !recovered
                .recording
                .events()
                .iter()
                .any(|event| matches!(event.kind, Event::Input { .. }))
        );
        let mut playback = Playback::new(recovered.recording, options()).unwrap();
        playback.seek(playback.duration()).unwrap();
        assert_eq!(playback.session().screen_text().unwrap(), "prefix");
        let restarted = Buffer::default();
        playback
            .session_mut()
            .start_recording_to(restarted.clone(), JournalOptions::default())
            .unwrap();
        playback.session_mut().feed(b" restarted").unwrap();
        playback.session_mut().stop_stream().unwrap();
        let recovered = read(&restarted.0.borrow());
        assert_eq!(recovered.status, RecoveryStatus::Complete);
        let mut playback = Playback::new(recovered.recording, options()).unwrap();
        playback.seek(playback.duration()).unwrap();
        assert_eq!(
            playback.session().screen_text().unwrap(),
            "prefix restarted"
        );
    }
}

#[test]
fn journal_started_after_exit_retains_the_existing_terminal_and_exit_status() {
    let mut source = Session::attach(options(), Buffer::default()).unwrap();
    source.feed(b"finished").unwrap();
    source.finish_attached(9).unwrap();
    let bytes = Buffer::default();
    source
        .start_recording_to(bytes.clone(), JournalOptions::default())
        .unwrap();
    source.stop_stream().unwrap();
    let recovered = read(&bytes.0.borrow());
    let mut playback = Playback::new(recovered.recording, options()).unwrap();
    playback.seek(playback.duration()).unwrap();
    assert_eq!(playback.exit_code(), Some(9));
    assert_eq!(playback.session().screen_text().unwrap(), "finished");
}

#[cfg(unix)]
#[test]
fn durable_pending_byte_retention_stops_without_writing_a_partial_frame() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("bounded.journal");
    let mut source = Session::replay(options()).unwrap();
    source
        .start_recording(crate::recording::Options::default())
        .unwrap();
    let initial = source.stop_recording().unwrap();
    let header = serde_json::to_vec(&HeaderRef {
        version: 1,
        size: initial.initial_size(),
        initial_viewport_row: initial.initial_viewport_row,
        checkpoint: &initial.checkpoints()[0],
    })
    .unwrap();
    let limit = header.len() * 2 + 4;
    let handle = source
        .start_durable_recording(
            &path,
            JournalOptions {
                max_pending_bytes: limit,
                ..JournalOptions::default()
            },
        )
        .unwrap();
    let output = vec![b'x'; limit];
    assert_eq!(
        source.feed(&output).unwrap_err().kind(),
        crate::ErrorKind::Io(io::ErrorKind::WouldBlock)
    );
    assert!(!source.is_streaming());
    assert_eq!(
        handle.flush().unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    assert_eq!(
        handle.check().unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    let recovered = JournalRecovery::read(
        std::fs::File::open(path).unwrap(),
        JournalReadLimits::default(),
    )
    .unwrap();
    assert_eq!(recovered.status, RecoveryStatus::Open);
    assert_eq!(recovered.recording.events().len(), 2);
    let playback = Playback::new(recovered.recording, options()).unwrap();
    assert_eq!(playback.session().screen_text().unwrap(), "");
}

#[cfg(unix)]
#[test]
fn durable_file_is_private_and_cannot_replace_files_or_follow_final_symlinks() {
    use std::{
        fs,
        os::unix::fs::{PermissionsExt, symlink},
    };
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("capture.journal");
    let mut source = Session::replay(options()).unwrap();
    let handle = source
        .start_durable_recording(&path, JournalOptions::default())
        .unwrap();
    source.feed(b"persisted before stop").unwrap();
    handle.flush().unwrap();
    let opened =
        JournalRecovery::read(fs::File::open(&path).unwrap(), JournalReadLimits::default())
            .unwrap();
    assert_eq!(opened.status, RecoveryStatus::Open);
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    source.stop_stream().unwrap();
    let original = fs::read(&path).unwrap();
    assert!(
        source
            .start_durable_recording(&path, JournalOptions::default())
            .is_err()
    );
    assert_eq!(fs::read(&path).unwrap(), original);
    let link = directory.path().join("link");
    symlink(&path, &link).unwrap();
    assert!(
        source
            .start_durable_recording(&link, JournalOptions::default())
            .is_err()
    );
    assert_eq!(fs::read(path).unwrap(), original);
}

#[test]
fn durability_policies_preserve_flush_stop_and_torn_tail_recovery() {
    for durability in [
        JournalDurability::EveryFrame,
        JournalDurability::GroupCommit {
            max_frames: 2,
            max_bytes: 128,
        },
        JournalDurability::OnFlush,
    ] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("policy.journal");
        let mut source = Session::replay(options()).unwrap();
        let handle = source
            .start_durable_recording(
                &path,
                JournalOptions {
                    durability,
                    ..Default::default()
                },
            )
            .unwrap();
        source.feed(b"A").unwrap();
        source.feed(b"B").unwrap();
        handle.flush().unwrap();
        let opened = read(&std::fs::read(&path).unwrap());
        assert_eq!(opened.status, RecoveryStatus::Open);
        let mut playback = Playback::new(opened.recording, options()).unwrap();
        playback.seek(playback.duration()).unwrap();
        assert_eq!(playback.session().screen_text().unwrap(), "AB");
        source.feed(b"C").unwrap();
        source.stop_stream().unwrap();
        handle.check().unwrap();
        let bytes = std::fs::read(path).unwrap();
        assert_eq!(read(&bytes).status, RecoveryStatus::Complete);
        let recovered = read(&bytes[..bytes.len() - 1]);
        assert_eq!(recovered.status, RecoveryStatus::IncompleteTail);
        let mut playback = Playback::new(recovered.recording, options()).unwrap();
        playback.seek(playback.duration()).unwrap();
        assert_eq!(playback.session().screen_text().unwrap(), "ABC");
    }
}

// Run only on a private, bounded filesystem. The write attempt is capped at 32 frames.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires TERMINAL_ENGINE_ENOSPC_DIR on a private 64 KiB filesystem"]
fn disk_exhaustion_recovers_complete_prefix_and_restarts_in_a_new_journal() {
    let root = std::env::var_os("TERMINAL_ENGINE_ENOSPC_DIR").expect("private bounded filesystem");
    for durability in [
        JournalDurability::EveryFrame,
        JournalDurability::GroupCommit {
            max_frames: 2,
            max_bytes: 65536,
        },
        JournalDurability::OnFlush,
    ] {
        let directory = tempfile::tempdir_in(&root).unwrap();
        let path = directory.path().join("full.journal");
        let mut source = Session::replay(options()).unwrap();
        let handle = source
            .start_durable_recording(
                &path,
                JournalOptions {
                    durability,
                    ..JournalOptions::default()
                },
            )
            .unwrap();
        source.feed(b"acknowledged prefix").unwrap();
        handle.flush().unwrap();
        let acknowledged = std::fs::metadata(&path).unwrap().len();
        let output = vec![b'x'; 8192];
        let mut failed = false;
        for _ in 0..32 {
            source.feed(&output).unwrap();
            if let Err(error) = handle.flush() {
                assert_eq!(error.kind(), io::ErrorKind::StorageFull);
                failed = true;
                break;
            }
        }
        assert!(
            failed,
            "filesystem did not fill within the bounded write attempt"
        );
        assert_eq!(
            handle.check().unwrap_err().kind(),
            io::ErrorKind::StorageFull
        );
        assert!(handle.marker("must not retry").is_err());
        assert!(source.stop_stream().is_err());
        source.feed(b"terminal remains usable").unwrap();
        let recovered = JournalRecovery::read(
            std::fs::File::open(&path).unwrap(),
            JournalReadLimits::default(),
        )
        .unwrap();
        assert!(matches!(
            recovered.status,
            RecoveryStatus::Open | RecoveryStatus::IncompleteTail
        ));
        assert!(recovered.valid_bytes >= acknowledged);
        let mut playback = Playback::new(recovered.recording, options()).unwrap();
        playback.seek(Duration::MAX).unwrap();
        // Release space only after reopening and validating the failed journal.
        std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(0)
            .unwrap();
        let restart = directory.path().join("restart.journal");
        playback
            .session_mut()
            .start_durable_recording(
                &restart,
                JournalOptions {
                    durability,
                    ..JournalOptions::default()
                },
            )
            .unwrap();
        playback.session_mut().feed(b"\r\nrestarted").unwrap();
        playback.session_mut().stop_stream().unwrap();
        let recovered = JournalRecovery::read(
            std::fs::File::open(&restart).unwrap(),
            JournalReadLimits::default(),
        )
        .unwrap();
        assert_eq!(recovered.status, RecoveryStatus::Complete);
        let mut playback = Playback::new(recovered.recording, options()).unwrap();
        playback.seek(Duration::MAX).unwrap();
        assert!(
            playback
                .session()
                .screen_text()
                .unwrap()
                .ends_with("restarted")
        );
    }
}

#[test]
fn journal_embeds_acquisitions_and_drops_an_unfinished_resource_output() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(&[12, 34, 56]).unwrap();
    let bytes = Buffer::default();
    let mut source = Session::replay(SessionOptions {
        image_file_access: true,
        ..options()
    })
    .unwrap();
    source
        .start_recording_to(bytes.clone(), JournalOptions::default())
        .unwrap();
    source.feed(b"before").unwrap();
    source
        .feed(
            format!(
                "\x1b_Ga=t,f=24,s=1,v=1,i=17,t=f,q=2;{}\x1b\\",
                STANDARD.encode(file.path().to_str().unwrap()),
            )
            .as_bytes(),
        )
        .unwrap();
    source.stop_stream().unwrap();
    drop(file);
    let recovered = read(&bytes.0.borrow());
    assert_eq!(recovered.status, RecoveryStatus::Complete);
    let mut playback = Playback::new(recovered.recording, options()).unwrap();
    playback.seek(Duration::MAX).unwrap();
    playback
        .session()
        .with_image(17, |image| assert_eq!(image.pixels, [12, 34, 56]))
        .unwrap();

    let bytes = bytes.0.borrow();
    let mut saw_image_output = false;
    for (offset, end) in frames(&bytes).into_iter().skip(1) {
        let value: serde_json::Value = serde_json::from_slice(&bytes[offset + 4..end]).unwrap();
        if value["event"]["type"] == "images"
            && !value["event"]["images"].as_array().unwrap().is_empty()
        {
            saw_image_output = true;
            for end in [offset, offset + (end - offset) / 2] {
                let recovered = read(&bytes[..end]);
                let mut playback = Playback::new(recovered.recording, options()).unwrap();
                playback.seek(Duration::MAX).unwrap();
                assert_eq!(playback.session().screen_text().unwrap(), "before");
                assert!(playback.session().with_image(17, |_| ()).is_err());
            }
            break;
        }
    }
    assert!(saw_image_output);
}
