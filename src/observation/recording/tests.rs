use super::*;
use crate::{Session, SessionMode, SessionOptions};

fn options() -> SessionOptions {
    SessionOptions {
        columns: 20,
        rows: 3,
        cell_width: 8,
        cell_height: 16,
        ..SessionOptions::default()
    }
}

fn size() -> PtySize {
    PtySize {
        columns: 20,
        rows: 3,
        width: 160,
        height: 48,
    }
}

fn recorder(session: &mut Session, record_input: bool) -> SessionRecorder {
    SessionRecorder::new(
        session.snapshot().unwrap(),
        Some(session.checkpoint_continuation().unwrap()),
        size(),
        Options {
            record_input,
            checkpoint_interval: Duration::ZERO,
        },
        None,
    )
    .unwrap()
}

fn fixed_times(recording: &mut Recording) {
    for (index, event) in recording.events.iter_mut().enumerate() {
        event.at = Duration::from_secs(index as u64);
    }
    for checkpoint in &mut recording.checkpoints {
        checkpoint.at = recording.events[checkpoint.event_index - 1].at;
    }
}

#[test]
fn input_capture_requires_explicit_permission_and_preserves_binary_bytes() {
    let mut session = Session::replay(options()).unwrap();
    let mut private = recorder(&mut session, false);
    private.input(b"password\r");
    private.output(b"visible");
    let recording = private.finish();
    assert!(
        !recording
            .events()
            .iter()
            .any(|event| matches!(event.kind, Event::Input { .. }))
    );
    assert!(
        !String::from_utf8(recording.to_json().unwrap())
            .unwrap()
            .contains("password")
    );

    let mut opted_in = recorder(&mut session, true);
    opted_in.input(b"\xff\0\r");
    let recording = Recording::from_json(&opted_in.finish().to_json().unwrap()).unwrap();
    assert!(
        recording
            .events()
            .iter()
            .any(|event| matches!(&event.kind, Event::Input { bytes } if bytes == b"\xff\0\r"))
    );
}

#[test]
fn bounded_capture_stops_at_a_replayable_prefix_without_replacing_it() {
    let mut session = Session::replay(options()).unwrap();
    let limits = RetentionLimits {
        max_events: 4,
        max_heap_bytes: 1024 * 1024,
    };
    session
        .start_recording_with_limits(
            Options {
                record_input: false,
                checkpoint_interval: Duration::ZERO,
            },
            limits,
        )
        .unwrap();
    session.feed(b"A").unwrap();
    session.feed(b"\x1b[3").unwrap();
    session.feed(b"1mNOT CAPTURED").unwrap();
    assert!(!session.is_recording());
    let stopped = session.recording_status().unwrap();
    assert_eq!(stopped.stopped, Some(RetentionLimit::Events));
    assert_eq!(stopped.retained_events, 4);
    assert!(stopped.retained_heap_bytes <= limits.max_heap_bytes);
    session.feed(b"STILL LIVE").unwrap();
    assert_eq!(session.recording_status(), Some(stopped));
    assert!(session.start_recording(Options::default()).is_err());
    let recording = session.stop_recording().unwrap();
    assert_eq!(recording.events().len(), 4);
    assert_eq!(recording.retained_heap_bytes(), stopped.retained_heap_bytes);
    let recording = Recording::from_json(&recording.to_json().unwrap()).unwrap();
    assert_eq!(
        recording.retention_stop_reason(),
        Some(RetentionLimit::Events)
    );
    let mut playback = Playback::new(recording, options()).unwrap();
    playback.seek(Duration::MAX).unwrap();
    assert_eq!(playback.session().screen_text().unwrap(), "A");
    playback.session_mut().feed(b"1mRESUMED").unwrap();
    assert_eq!(playback.session().screen_text().unwrap(), "ARESUMED");
    playback.seek(Duration::ZERO).unwrap();
    assert_eq!(playback.session().screen_text().unwrap(), "");
    assert!(session.recording_status().is_none());
    session.start_recording(Options::default()).unwrap();
}

#[test]
fn checkpoint_memory_stop_preserves_the_already_captured_output() {
    let mut session = Session::replay(options()).unwrap();
    session.start_recording(Options::default()).unwrap();
    let initial_bytes = session.recording_status().unwrap().retained_heap_bytes;
    session.stop_recording().unwrap();
    let limits = RetentionLimits {
        max_events: 100,
        max_heap_bytes: initial_bytes + 3 * std::mem::size_of::<RecordedEvent>() + 1,
    };
    session
        .start_recording_with_limits(
            Options {
                checkpoint_interval: Duration::ZERO,
                ..Options::default()
            },
            limits,
        )
        .unwrap();
    session.feed(b"A").unwrap();
    let stopped = session.recording_status().unwrap();
    assert_eq!(stopped.stopped, Some(RetentionLimit::HeapBytes));
    assert!(stopped.retained_heap_bytes <= limits.max_heap_bytes);
    let recording = session.stop_recording().unwrap();
    assert_eq!(recording.checkpoints().len(), 1);
    assert_eq!(
        recording.retention_stop_reason(),
        Some(RetentionLimit::HeapBytes)
    );
    let mut playback = Playback::new(recording, options()).unwrap();
    playback.seek(Duration::MAX).unwrap();
    assert_eq!(playback.session().screen_text().unwrap(), "A");
}

#[test]
fn bounded_input_keeps_privacy_and_stops_before_copying_an_oversized_event() {
    let mut session = Session::replay(options()).unwrap();
    let snapshot = session.snapshot().unwrap();
    let continuation = Some(session.checkpoint_continuation().unwrap());
    let mut recorder = SessionRecorder::new_with_limits(
        snapshot,
        continuation,
        size(),
        Options::default(),
        None,
        Some(RetentionLimits {
            max_events: 3,
            max_heap_bytes: 1024 * 1024,
        }),
    )
    .unwrap();
    let before = recorder.status();
    recorder.input(b"PRIVATE INPUT");
    assert_eq!(recorder.status(), before);
    recorder.output(b"visible");
    recorder.output(&vec![b'X'; 1024 * 1024]);
    assert_eq!(recorder.status().stopped, Some(RetentionLimit::Events));
    let recording = recorder.finish();
    let json = String::from_utf8(recording.to_json().unwrap()).unwrap();
    assert!(!json.contains("PRIVATE INPUT"));
    assert_eq!(recording.events().len(), 3);

    let mut opted_in = SessionRecorder::new_with_limits(
        session.snapshot().unwrap(),
        Some(session.checkpoint_continuation().unwrap()),
        size(),
        Options {
            record_input: true,
            ..Options::default()
        },
        None,
        Some(RetentionLimits {
            max_events: 10,
            max_heap_bytes: 1024 * 1024,
        }),
    )
    .unwrap();
    opted_in.input(b"allowed");
    opted_in.input(&vec![b'X'; 1024 * 1024]);
    assert_eq!(opted_in.status().stopped, Some(RetentionLimit::HeapBytes));
    assert!(!opted_in.records_input());
    let stopped = opted_in.status();
    opted_in.input(b"DO NOT RETAIN");
    assert_eq!(opted_in.status(), stopped);
    let recording = opted_in.finish();
    assert!(
        recording
            .events()
            .iter()
            .any(|event| { matches!(&event.kind, Event::Input { bytes } if bytes == b"allowed") })
    );
    let mut playback = Playback::new(recording, options()).unwrap();
    playback.seek(Duration::MAX).unwrap();
    assert_eq!(playback.session().screen_text().unwrap(), "");
}

#[test]
fn playback_seeks_across_native_parser_checkpoint_resize_input_and_exit() {
    let mut session = Session::replay(options()).unwrap();
    let mut recorder = recorder(&mut session, true);
    session.feed(b"\x1b[3").unwrap();
    recorder.output(b"\x1b[3");
    recorder.checkpoint(
        session.snapshot().unwrap(),
        session.checkpoint_continuation().unwrap(),
    );
    session.feed(b"1mRED").unwrap();
    recorder.output(b"1mRED");
    session.resize(12, 4, 8, 16).unwrap();
    recorder.resize(PtySize {
        columns: 12,
        rows: 4,
        width: 96,
        height: 64,
    });
    recorder.input(b"DO NOT REPLAY INPUT");
    recorder.exited(7);
    let mut recording = recorder.finish();
    fixed_times(&mut recording);
    let mut playback = Playback::new(recording, options()).unwrap();
    playback.seek(Duration::from_secs(2)).unwrap();
    assert_eq!(playback.session().screen_text().unwrap(), "RED");
    assert_eq!(playback.session().mode(), SessionMode::Replay);
    assert!(!playback.session().is_alive());
    playback.seek(Duration::from_secs(5)).unwrap();
    assert_eq!(playback.session().info().columns, 12);
    assert_eq!(playback.session().info().rows, 4);
    assert_eq!(playback.exit_code(), Some(7));
    assert_eq!(playback.session().screen_text().unwrap(), "RED");
    playback.seek(Duration::ZERO).unwrap();
    assert_eq!(playback.session().info().columns, 20);
    assert_eq!(playback.exit_code(), None);
    assert_eq!(playback.session().screen_text().unwrap(), "");
}

#[test]
fn exit_replay_closes_unfinished_commands_in_linear_playback_and_seek() {
    let mut source = Session::replay(options()).unwrap();
    let mut recorder = recorder(&mut source, true);
    let first = b"\x1b]133;C\x07unfinished";
    source.feed(first).unwrap();
    recorder.output(first);
    recorder.exited(23);
    // Older replay writers could checkpoint an active command after recording
    // exit. Restoring that checkpoint must still observe its process boundary.
    recorder.checkpoint(
        source.snapshot().unwrap(),
        source.checkpoint_continuation().unwrap(),
    );
    let late = b"\r\n\x1b]133;C\x07late";
    source.feed(late).unwrap();
    recorder.output(late);
    recorder.input(b"DO NOT REPLAY INPUT");
    recorder.checkpoint(
        source.snapshot().unwrap(),
        source.checkpoint_continuation().unwrap(),
    );
    let mut native = recorder.finish();
    fixed_times(&mut native);
    let mut recordings = vec![native.clone()];
    for version in [AsciicastVersion::V2, AsciicastVersion::V3] {
        let cast = native
            .to_asciicast_with_options(AsciicastExportOptions {
                version,
                include_input: true,
                ..Default::default()
            })
            .unwrap();
        recordings.push(
            Recording::from_asciicast_with_options(
                cast.as_bytes(),
                options(),
                AsciicastImportOptions {
                    record_input: true,
                    checkpoint_interval: Duration::ZERO,
                    ..Default::default()
                },
            )
            .unwrap(),
        );
    }
    for recording in recordings {
        #[cfg(feature = "document")]
        {
            let document = crate::document::Document::from_recording(
                &recording,
                options(),
                Default::default(),
            )
            .unwrap();
            assert_eq!(document.commands().len(), 2);
            for command in document.commands() {
                assert_eq!(command.boundary, crate::document::Boundary::ProcessExit);
                assert_eq!(command.exit_code, None);
                assert_eq!(
                    command.output,
                    crate::document::Output::Unavailable(
                        crate::document::Unavailable::MissingCompletion
                    )
                );
            }
        }
        let mut playback = Playback::new(recording, options()).unwrap();
        playback.play();
        playback.advance(Duration::from_secs(1)).unwrap();
        assert!(playback.session().active_command().is_some());
        playback.advance(Duration::from_secs(1)).unwrap();
        let command = playback.session().last_command().unwrap();
        assert_eq!(command.boundary, Some(crate::CommandBoundary::ProcessExit));
        assert_eq!(command.exit_code, None);
        assert!(command.ended_at.is_none());
        assert!(playback.session().last_completed_command().is_none());
        playback.advance(Duration::from_secs(3)).unwrap();
        assert!(playback.session().active_command().is_none());
        for position in [2, 3, 4, 5] {
            playback.seek(Duration::from_secs(position)).unwrap();
            if position == 2 {
                let command = playback.session().last_command().unwrap();
                assert_eq!(command.boundary, Some(crate::CommandBoundary::ProcessExit));
                assert_eq!(command.exit_code, None);
                assert!(command.ended_at.is_none());
            }
            assert_eq!(playback.exit_code(), Some(23));
            assert!(playback.session().active_command().is_none());
            assert_eq!(
                playback.session().intelligence().process.unwrap().exit_code,
                23
            );
            assert_eq!(playback.session().mode(), SessionMode::Replay);
            assert!(!playback.session().is_alive());
            assert_eq!(playback.session().info().pid, None);
            assert!(
                !playback
                    .session()
                    .screen_text()
                    .unwrap()
                    .contains("DO NOT REPLAY INPUT")
            );
        }
        playback.seek(Duration::from_secs(1)).unwrap();
        assert!(playback.session().active_command().is_some());
        assert_eq!(playback.exit_code(), None);
        assert!(playback.session().intelligence().process.is_none());
    }
}

#[cfg(unix)]
#[test]
fn directory_sync_handles_bare_and_nested_paths_and_propagates_errors() {
    sync_parent_directory(std::path::Path::new("capture.journal")).unwrap();
    let directory = tempfile::tempdir().unwrap();
    sync_parent_directory(&directory.path().join("capture.journal")).unwrap();
    let error = sync_parent_directory(&directory.path().join("missing").join("capture.journal"))
        .unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
    #[cfg(target_os = "linux")]
    assert!(sync_parent_directory(std::path::Path::new("/proc/self/capture.journal")).is_err());
}

#[test]
fn playback_speed_and_position_use_explicit_elapsed_time_without_sleeping() {
    let recording = Recording::from_asciicast(
        b"{\"version\":2,\"width\":20,\"height\":3,\"duration\":4}\n[1,\"o\",\"A\"]\n[3,\"o\",\"B\"]\n", options(),
    ).unwrap();
    let mut playback = Playback::new(recording, options()).unwrap();
    for speed in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        assert!(playback.set_speed(speed).is_err());
    }
    playback.set_speed(2.0).unwrap();
    playback.play();
    assert!(playback.next_deadline().is_some());
    playback.advance(Duration::from_millis(500)).unwrap();
    assert_eq!(playback.position(), Duration::from_secs(1));
    assert_eq!(playback.session().screen_text().unwrap(), "A");
    playback.advance(Duration::from_secs(1)).unwrap();
    assert_eq!(playback.position(), Duration::from_secs(3));
    assert_eq!(playback.session().screen_text().unwrap(), "AB");
    playback.advance(Duration::MAX).unwrap();
    assert_eq!(playback.position(), Duration::from_secs(4));
    assert!(playback.is_finished());
    assert!(!playback.is_playing());
    assert!(playback.next_deadline().is_none());
    playback.seek(Duration::ZERO).unwrap();
    playback.advance(Duration::from_secs(4)).unwrap();
    assert_eq!(playback.position(), Duration::ZERO);
}

#[test]
fn asciicast_import_handles_relative_times_and_opt_in_input() {
    let v1 = br#"{"version":1,"width":20,"height":3,"stdout":[[0.25,"A"],[0.5,"B"]]}"#;
    let recording = Recording::from_asciicast(v1, options()).unwrap();
    assert_eq!(recording.duration(), Duration::from_millis(750));
    let v3 = b"{\"version\":3,\"term\":{\"cols\":20,\"rows\":3}}\n[0.25,\"o\",\"A\"]\n[0.5,\"i\",\"SECRET\"]\n[0.25,\"r\",\"10x4\"]\n[0.5,\"x\",\"4\"]\n";
    let recording = Recording::from_asciicast(v3, options()).unwrap();
    assert_eq!(recording.duration(), Duration::from_millis(1500));
    assert!(
        !recording
            .events()
            .iter()
            .any(|event| matches!(event.kind, Event::Input { .. }))
    );
    let recording = Recording::from_asciicast_with_options(
        v3,
        options(),
        AsciicastImportOptions {
            record_input: true,
            checkpoint_interval: Duration::ZERO,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        recording
            .events()
            .iter()
            .any(|event| matches!(&event.kind, Event::Input { bytes } if bytes == b"SECRET"))
    );
    let mut playback = Playback::new(recording, options()).unwrap();
    playback.seek(Duration::MAX).unwrap();
    assert_eq!(playback.session().info().columns, 10);
    assert_eq!(playback.exit_code(), Some(4));
    assert_eq!(playback.session().screen_text().unwrap(), "A");
}

#[test]
fn standard_asciicast_preserves_visible_initial_state_and_ignores_native_extension() {
    let mut session = Session::replay(options()).unwrap();
    session.feed(b"\x1b[31mBEFORE").unwrap();
    let mut recorder = recorder(&mut session, true);
    recorder.output(b"AFTER");
    recorder.input(b"SECRET");
    let recording = recorder.finish();
    session.feed(b"AFTER").unwrap();
    let expected_vt = session
        .read(crate::ReadScope::Screen, crate::ReadFormat::Vt)
        .unwrap();
    let cast = recording.to_asciicast().unwrap();
    assert!(!cast.contains("terminal_engine"));
    assert!(!cast.contains("SECRET"));
    let imported = Recording::from_asciicast(cast.as_bytes(), options()).unwrap();
    let mut playback = Playback::new(imported, options()).unwrap();
    playback.seek(Duration::MAX).unwrap();
    assert_eq!(playback.session().screen_text().unwrap(), "BEFOREAFTER");
    assert_eq!(
        playback
            .session()
            .read(crate::ReadScope::Screen, crate::ReadFormat::Vt)
            .unwrap(),
        expected_vt
    );

    let untrusted = b"{\"version\":2,\"width\":20,\"height\":3,\"terminal_engine\":{\"snapshot\":\"not-base64\",\"size\":{\"columns\":20,\"rows\":3,\"cell_width\":8,\"cell_height\":16},\"bootstrap_events\":1}}\n[0,\"o\",\"SAFE\"]\n";
    let imported = Recording::from_asciicast(untrusted, options()).unwrap();
    assert_eq!(
        Playback::new(imported, options())
            .unwrap()
            .session()
            .screen_text()
            .unwrap(),
        "SAFE"
    );
    assert!(
        Recording::from_asciicast_with_options(
            untrusted,
            options(),
            AsciicastImportOptions {
                trust_native_snapshot: true,
                ..Default::default()
            }
        )
        .is_err()
    );
}

#[test]
fn standard_asciicast_omits_prior_history_unless_native_export_is_consented() {
    let mut session = Session::replay(options()).unwrap();
    session
        .feed(b"PRIOR_SECRET\r\nPUBLIC ONE\r\nPUBLIC TWO\r\nPUBLIC THREE")
        .unwrap();
    let recording = recorder(&mut session, false).finish();
    for version in [AsciicastVersion::V2, AsciicastVersion::V3] {
        let cast = recording
            .to_asciicast_with_options(AsciicastExportOptions {
                version,
                ..Default::default()
            })
            .unwrap();
        assert!(!cast.contains("PRIOR_SECRET"));
        assert!(!cast.contains("terminal_engine"));
        let imported = Recording::from_asciicast(cast.as_bytes(), options()).unwrap();
        let mut playback = Playback::new(imported, options()).unwrap();
        playback.seek(Duration::MAX).unwrap();
        assert_eq!(
            playback.session().screen_text().unwrap(),
            "PUBLIC ONE\nPUBLIC TWO\nPUBLIC THREE"
        );
        assert_eq!(
            playback
                .session()
                .read(crate::ReadScope::History, crate::ReadFormat::Plain)
                .unwrap(),
            ""
        );

        let consented = recording
            .to_asciicast_with_options(AsciicastExportOptions {
                version,
                include_native_snapshot: true,
                ..Default::default()
            })
            .unwrap();
        let imported = Recording::from_asciicast_with_options(
            consented.as_bytes(),
            options(),
            AsciicastImportOptions {
                trust_native_snapshot: true,
                ..Default::default()
            },
        )
        .unwrap();
        let playback = Playback::new(imported, options()).unwrap();
        assert_eq!(
            playback
                .session()
                .read(crate::ReadScope::History, crate::ReadFormat::Plain)
                .unwrap(),
            "PRIOR_SECRET"
        );
    }
}

#[test]
fn standard_asciicast_bounds_scrolled_viewport_and_omits_hidden_cursor_state() {
    let mut session = Session::replay(options()).unwrap();
    session
        .feed(
            b"ABOVE_SECRET\r\nVIEW A\r\nVIEW B\r\nVIEW C\r\nHIDDEN_CURSOR_SECRET\
              \x1b]8;;https://CURSOR_ONLY_URI\x1b\\\x1b]7;file:///PRIVATE_DIR\x1b\\",
        )
        .unwrap();
    session
        .scroll(crate::ScrollNavigation::Row { row: 1 })
        .unwrap();
    session.start_recording(Options::default()).unwrap();
    let recording = session.stop_recording().unwrap();
    // The viewport offset must survive native JSON, since native snapshots omit it.
    let recording = Recording::from_json(&recording.to_json().unwrap()).unwrap();
    for version in [AsciicastVersion::V2, AsciicastVersion::V3] {
        let cast = recording
            .to_asciicast_with_options(AsciicastExportOptions {
                version,
                ..Default::default()
            })
            .unwrap();
        for secret in [
            "ABOVE_SECRET",
            "HIDDEN_CURSOR_SECRET",
            "CURSOR_ONLY_URI",
            "PRIVATE_DIR",
        ] {
            assert!(!cast.contains(secret), "disclosed {secret}");
        }
        let imported = Recording::from_asciicast(cast.as_bytes(), options()).unwrap();
        let mut playback = Playback::new(imported, options()).unwrap();
        playback.seek(Duration::MAX).unwrap();
        assert_eq!(
            playback.session().screen_text().unwrap(),
            "VIEW A\nVIEW B\nVIEW C"
        );
        assert_eq!(
            playback
                .session()
                .read(crate::ReadScope::History, crate::ReadFormat::Plain)
                .unwrap(),
            ""
        );
    }
}

#[test]
fn trusted_native_asciicast_preserves_inactive_screen_only_with_explicit_permission() {
    let mut session = Session::replay(options()).unwrap();
    session
        .feed(b"PRIVATE PRIMARY\x1b[?1049h\x1b[HVISIBLE")
        .unwrap();
    let portable = recorder(&mut session, false)
        .finish()
        .to_asciicast()
        .unwrap();
    assert!(!portable.contains("PRIVATE PRIMARY"));
    assert!(!portable.contains("terminal_engine"));
    let recording = recorder(&mut session, false).finish();
    let cast = recording
        .to_asciicast_with_options(AsciicastExportOptions {
            version: AsciicastVersion::V3,
            include_native_snapshot: true,
            ..Default::default()
        })
        .unwrap();
    let imported = Recording::from_asciicast_with_options(
        cast.as_bytes(),
        options(),
        AsciicastImportOptions {
            trust_native_snapshot: true,
            ..Default::default()
        },
    )
    .unwrap();
    let mut playback = Playback::new(imported, options()).unwrap();
    assert_eq!(playback.session().screen_text().unwrap(), "VISIBLE");
    playback.session_mut().feed(b"\x1b[?1049l").unwrap();
    assert_eq!(playback.session().screen_text().unwrap(), "PRIVATE PRIMARY");
    let standard = Recording::from_asciicast(cast.as_bytes(), options()).unwrap();
    let mut playback = Playback::new(standard, options()).unwrap();
    playback.seek(Duration::MAX).unwrap();
    assert_eq!(playback.session().screen_text().unwrap().trim(), "VISIBLE");
    playback.session_mut().feed(b"\x1b[?1049l").unwrap();
    assert!(
        !playback
            .session()
            .screen_text()
            .unwrap()
            .contains("PRIVATE PRIMARY")
    );
}

#[test]
fn asciicast_joins_split_utf8_without_loss_and_rejects_arbitrary_bytes() {
    let mut session = Session::replay(options()).unwrap();
    let mut recorder = recorder(&mut session, false);
    recorder.output(b"\xf0\x9f");
    recorder.output(b"\x98\x80!");
    let recording = recorder.finish();
    for version in [AsciicastVersion::V2, AsciicastVersion::V3] {
        let cast = recording
            .to_asciicast_with_options(AsciicastExportOptions {
                version,
                ..Default::default()
            })
            .unwrap();
        let imported = Recording::from_asciicast(cast.as_bytes(), options()).unwrap();
        let mut playback = Playback::new(imported, options()).unwrap();
        playback.seek(Duration::MAX).unwrap();
        assert_eq!(playback.session().screen_text().unwrap(), "😀!");
    }
    let mut recorder = self::recorder(&mut session, false);
    recorder.output(b"\xff");
    let recording = recorder.finish();
    assert!(recording.to_asciicast().is_err());
    let restored = Recording::from_json(&recording.to_json().unwrap()).unwrap();
    assert!(
        restored
            .events()
            .iter()
            .any(|event| matches!(&event.kind, Event::Output { bytes } if bytes == b"\xff"))
    );
}

#[test]
fn malformed_timelines_and_checkpoint_boundaries_return_errors() {
    let regressing =
        b"{\"version\":2,\"width\":20,\"height\":3}\n[2,\"o\",\"A\"]\n[1,\"o\",\"B\"]\n";
    assert!(Recording::from_asciicast(regressing, options()).is_err());
    let zero_geometry = b"{\"version\":2,\"width\":0,\"height\":3}\n";
    assert!(Recording::from_asciicast(zero_geometry, options()).is_err());
    let mut session = Session::replay(options()).unwrap();
    let recording = recorder(&mut session, false).finish();
    let mut value = serde_json::to_value(&recording).unwrap();
    value["checkpoints"][0]["event_index"] = 0.into();
    assert!(Recording::from_json(&serde_json::to_vec(&value).unwrap()).is_err());
}

#[test]
fn recorded_output_cannot_reuse_live_host_image_grants_during_import_or_seek() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use std::io::Write;

    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(&[12, 34, 56]).unwrap();
    let path = STANDARD.encode(file.path().to_str().unwrap());
    let sequence = format!("\x1b_Ga=t,f=24,s=1,v=1,i=17,t=f;{path}\x1b\\");
    let live_options = SessionOptions {
        image_file_access: true,
        image_temp_file_access: true,
        image_shared_memory_access: true,
        ..options()
    };
    let mut live = Session::replay(live_options.clone()).unwrap();
    live.feed(sequence.as_bytes()).unwrap();
    assert_eq!(
        live.with_image(17, |image| image.pixels.to_vec()).unwrap(),
        [12, 34, 56]
    );

    let mut source = Session::replay(options()).unwrap();
    source.start_recording(Options::default()).unwrap();
    source.feed(sequence.as_bytes()).unwrap();
    let recording = source.stop_recording().unwrap();
    let cast = recording
        .to_asciicast_with_options(AsciicastExportOptions {
            include_native_snapshot: true,
            ..AsciicastExportOptions::default()
        })
        .unwrap();
    let mut recordings = vec![recording];
    for trust_native_snapshot in [false, true] {
        recordings.push(
            Recording::from_asciicast_with_options(
                cast.as_bytes(),
                live_options.clone(),
                AsciicastImportOptions {
                    trust_native_snapshot,
                    checkpoint_interval: Duration::ZERO,
                    ..AsciicastImportOptions::default()
                },
            )
            .unwrap(),
        );
    }
    for recording in recordings {
        // JSON roundtrips cannot lose the replay boundary.
        let recording = Recording::from_json(&recording.to_json().unwrap()).unwrap();
        let mut playback = Playback::new(recording, live_options.clone()).unwrap();
        playback.play();
        playback.advance(Duration::MAX).unwrap();
        assert!(playback.session().with_image(17, |_| ()).is_err());
        playback.seek(Duration::ZERO).unwrap();
        playback.seek(Duration::MAX).unwrap();
        assert!(playback.session().with_image(17, |_| ()).is_err());
    }
}

#[test]
fn recording_restores_initial_and_seek_extension_continuations() {
    for report in [
        b"\x1b]26;CodeAgent=codex\x1b".as_slice(),
        b"\x1b]3008;start=work;type=app\x1b".as_slice(),
    ] {
        let mut source = Session::replay(options()).unwrap();
        source.feed(report).unwrap();
        source
            .start_recording(Options {
                checkpoint_interval: Duration::ZERO,
                ..Options::default()
            })
            .unwrap();
        source.feed(b"\\").unwrap();
        source.feed(report).unwrap();
        source.feed(b"\\").unwrap();
        let mut recording = source.stop_recording().unwrap();
        fixed_times(&mut recording);
        let restored = Recording::from_json(&recording.to_json().unwrap()).unwrap();
        let mut playback = Playback::new(restored, options()).unwrap();
        assert!(playback.session().intelligence().contexts.is_empty());
        assert!(playback.session().intelligence().agent.is_none());
        playback.play();
        playback.advance(Duration::from_secs(1)).unwrap();
        if report.starts_with(b"\x1b]26;") {
            assert_eq!(
                playback.session().intelligence().agent.unwrap().code_agent,
                "codex"
            );
        } else {
            assert_eq!(playback.session().intelligence().contexts.len(), 1);
        }
        playback.seek(Duration::from_secs(2)).unwrap();
        assert!(playback.session().intelligence().contexts.is_empty());
        assert!(playback.session().intelligence().agent.is_none());
        playback.seek(Duration::from_secs(3)).unwrap();
        // Seek directly through the pending checkpoint, not the already-completed one.
        playback.seek(Duration::from_secs(2)).unwrap();
        playback.play();
        playback.advance(Duration::from_secs(1)).unwrap();
        if report.starts_with(b"\x1b]26;") {
            assert_eq!(
                playback.session().intelligence().agent.unwrap().code_agent,
                "codex"
            );
        } else {
            assert_eq!(playback.session().intelligence().contexts.len(), 1);
        }
    }
}

#[test]
fn legacy_recording_without_continuation_remains_readable() {
    let mut source = Session::replay(options()).unwrap();
    source.start_recording(Options::default()).unwrap();
    source.feed(b"legacy").unwrap();
    let recording = source.stop_recording().unwrap();
    let mut value = serde_json::to_value(recording).unwrap();
    value["version"] = serde_json::json!(1);
    for checkpoint in value["checkpoints"].as_array_mut().unwrap() {
        checkpoint.as_object_mut().unwrap().remove("continuation");
    }
    let recording = Recording::from_json(&serde_json::to_vec(&value).unwrap()).unwrap();
    let mut playback = Playback::new(recording, options()).unwrap();
    playback.seek(playback.duration()).unwrap();
    assert_eq!(playback.session().screen_text().unwrap(), "legacy");
}

#[test]
fn asciicast_continuation_requires_native_export_and_trusted_import() {
    let mut source = Session::replay(options()).unwrap();
    source.feed(b"\x1b]26;CodeAgent=codex\x1b").unwrap();
    source.start_recording(Options::default()).unwrap();
    let recording = source.stop_recording().unwrap();
    for version in [AsciicastVersion::V2, AsciicastVersion::V3] {
        let standard = recording
            .to_asciicast_with_options(AsciicastExportOptions {
                version,
                ..AsciicastExportOptions::default()
            })
            .unwrap();
        assert!(!standard.contains("continuation"));
        let native = recording
            .to_asciicast_with_options(AsciicastExportOptions {
                version,
                include_native_snapshot: true,
                ..AsciicastExportOptions::default()
            })
            .unwrap();
        let imported = Recording::from_asciicast_with_options(
            native.as_bytes(),
            options(),
            AsciicastImportOptions {
                trust_native_snapshot: true,
                ..AsciicastImportOptions::default()
            },
        )
        .unwrap();
        let mut playback = Playback::new(imported, options()).unwrap();
        assert!(playback.session().intelligence().agent.is_none());
        playback.session_mut().feed(b"\\").unwrap();
        assert_eq!(
            playback.session().intelligence().agent.unwrap().code_agent,
            "codex"
        );
        let imported = Recording::from_asciicast(native.as_bytes(), options()).unwrap();
        let mut playback = Playback::new(imported, options()).unwrap();
        playback.session_mut().feed(b"\\").unwrap();
        assert!(playback.session().intelligence().agent.is_none());

        let mut lines = native.lines();
        let mut header: serde_json::Value = serde_json::from_str(lines.next().unwrap()).unwrap();
        header["terminal_engine"]
            .as_object_mut()
            .unwrap()
            .remove("continuation");
        let legacy = format!("{}\n{}\n", header, lines.collect::<Vec<_>>().join("\n"));
        let imported = Recording::from_asciicast_with_options(
            legacy.as_bytes(),
            options(),
            AsciicastImportOptions {
                trust_native_snapshot: true,
                ..AsciicastImportOptions::default()
            },
        )
        .unwrap();
        let mut playback = Playback::new(imported, options()).unwrap();
        playback.session_mut().feed(b"\\").unwrap();
        assert!(playback.session().intelligence().agent.is_none());
    }
}

#[test]
fn recording_rejects_checkpoint_watermark_that_skips_output() {
    let mut source = Session::replay(options()).unwrap();
    source
        .start_recording(Options {
            checkpoint_interval: Duration::ZERO,
            ..Options::default()
        })
        .unwrap();
    source.feed(b"one").unwrap();
    let mut value = serde_json::to_value(source.stop_recording().unwrap()).unwrap();
    let watermark = &mut value["checkpoints"][1]["continuation"]["applied_bytes"];
    *watermark = serde_json::json!(watermark.as_u64().unwrap() + 1);
    assert!(Recording::from_json(&serde_json::to_vec(&value).unwrap()).is_err());
}
