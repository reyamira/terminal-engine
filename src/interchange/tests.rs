use super::*;
use crate::{
    Session, SessionMode, SessionOptions,
    document::{Options as DocumentOptions, Output, Reference},
    recording::{Event, RecordedEvent},
};
use std::time::Duration;

fn size() -> crate::recording::Size {
    crate::recording::Size {
        columns: 20,
        rows: 3,
        cell_width: 8,
        cell_height: 16,
    }
}

fn options() -> SessionOptions {
    let size = size();
    SessionOptions {
        columns: size.columns,
        rows: size.rows,
        cell_width: size.cell_width,
        cell_height: size.cell_height,
        ..SessionOptions::default()
    }
}

fn content() -> Disclosure {
    Disclosure {
        recording: true,
        command_output: true,
        semantic_timeline: true,
        annotations: true,
        metadata: true,
        images: true,
        ..Disclosure::default()
    }
}

#[test]
fn portable_roundtrip_combines_history_timeline_dimensions_and_binary_output() {
    let mut session = Session::replay(options()).unwrap();
    session.set_semantic_timeline_capacity(32);
    session.start_document(DocumentOptions::default()).unwrap();
    session
        .start_recording(crate::recording::Options::default())
        .unwrap();
    session
        .feed(b"\x1b]133;C\x07hello\x1b]133;D;0\x07\r\n")
        .unwrap();
    session.resize(24, 4, 8, 16).unwrap();
    session.feed(b"\xff").unwrap();
    let source = session.stop_recording().unwrap();
    let document = session.stop_document().unwrap();
    let timeline = session.semantic_timeline(0);
    let mut exchange = Exchange::capture(
        size(),
        Some(&source),
        Some(&document),
        Some(&timeline),
        content(),
        Limits::default(),
    )
    .unwrap();
    exchange.command_history =
        Some(CommandHistory::capture(&session.command_history(), Limits::default()).unwrap());
    let reference = exchange.commands[0].reference;
    exchange
        .metadata
        .insert("label".into(), "portable build".into());
    exchange.annotations.push(Annotation {
        id: "result".into(),
        text: "build result".into(),
        target: AnnotationTarget::Command {
            reference,
            range: Some(0..5),
        },
    });
    let bytes = exchange.export(content(), Limits::default()).unwrap();
    let imported = Exchange::import(&bytes, Limits::default()).unwrap();
    assert_eq!(imported.commands[0].reference, reference);
    assert_eq!(imported.commands[0].output.text(), Some("hello"));
    assert_eq!(imported.metadata["label"], "portable build");
    assert!(!imported.timeline.as_ref().unwrap().entries.is_empty());
    let observed = &imported.command_history.as_ref().unwrap().commands[0];
    assert!(observed.start_observed && observed.end_observed);
    assert_eq!(observed.boundary, Some(CommandBoundary::CommandEnd));
    assert!(observed.duration.is_some());
    let recording = imported.recording.unwrap();
    assert!(
        recording
            .events
            .iter()
            .any(|event| matches!(&event.kind, Event::Output { bytes } if bytes == b"\xff"))
    );
    let mut replay = recording
        .replay(Duration::MAX, options(), Limits::default())
        .unwrap();
    assert_eq!(replay.session.mode(), SessionMode::Replay);
    assert!(replay.session.screen_text().unwrap().contains("hello"));
    assert_eq!(replay.session.frame().unwrap().columns, 24);
    assert_eq!(replay.session.frame().unwrap().rows, 4);
}

#[test]
fn redaction_removes_all_sensitive_copies_and_dangling_annotations() {
    let mut exchange = Exchange::new(size());
    exchange.recording = Some(Recording {
        initial_size: size(),
        initial_ansi: "recording secret".into(),
        events: vec![
            RecordedEvent {
                at: Duration::ZERO,
                kind: Event::Started,
            },
            RecordedEvent {
                at: Duration::ZERO,
                kind: Event::Input {
                    bytes: b"password".to_vec(),
                },
            },
            RecordedEvent {
                at: Duration::from_secs(1),
                kind: Event::Stopped,
            },
        ],
        native_initial: Some(NativeState {
            snapshot: b"native secret".to_vec(),
            continuation: None,
        }),
        retention_stop: None,
    });
    let reference = Reference {
        document: uuid::Uuid::new_v4(),
        sequence: 1,
    };
    exchange.commands.push(Command {
        reference,
        command_id: 1,
        protocol: crate::ShellProtocol::Osc133,
        boundary: document::Boundary::Completed,
        exit_code: Some(0),
        output: Output::Available("command secret".into()),
        screen: Screen::Snapshot(b"screen secret".to_vec()),
    });
    exchange
        .metadata
        .insert("private".into(), "metadata secret".into());
    exchange.annotations.push(Annotation {
        id: "note".into(),
        text: "annotation secret".into(),
        target: AnnotationTarget::Command {
            reference,
            range: Some(0..7),
        },
    });
    let bytes = exchange
        .export(
            Disclosure {
                annotations: true,
                ..Disclosure::default()
            },
            Limits::default(),
        )
        .unwrap();
    let imported = Exchange::import(&bytes, Limits::default()).unwrap();
    assert!(imported.recording.is_none());
    assert!(imported.commands[0].output.text().is_none());
    assert!(matches!(
        imported.commands[0].screen,
        Screen::Unavailable(document::Unavailable::Privacy)
    ));
    assert!(imported.metadata.is_empty());
    assert!(imported.annotations.is_empty());
    assert!(
        imported.redactions.recording
            && imported.redactions.command_output
            && imported.redactions.annotations
    );
    assert!(!String::from_utf8_lossy(&bytes).contains("secret"));
}

#[test]
fn input_and_native_grants_are_independent_and_input_never_reaches_playback() {
    let mut exchange = Exchange::new(size());
    exchange.recording = Some(Recording {
        initial_size: size(),
        initial_ansi: "visible".into(),
        events: vec![
            RecordedEvent {
                at: Duration::ZERO,
                kind: Event::Started,
            },
            RecordedEvent {
                at: Duration::ZERO,
                kind: Event::Input {
                    bytes: b"do not execute".to_vec(),
                },
            },
            RecordedEvent {
                at: Duration::ZERO,
                kind: Event::Stopped,
            },
        ],
        native_initial: Some(NativeState {
            snapshot: vec![255],
            continuation: None,
        }),
        retention_stop: None,
    });
    let recording = exchange.recording.as_ref().unwrap();
    let portable = recording
        .replay(Duration::MAX, options(), Limits::default())
        .unwrap();
    assert_eq!(portable.session.screen_text().unwrap(), "visible");
    assert!(
        recording
            .replay_with_native_trust(Duration::MAX, options(), true, Limits::default())
            .is_err()
    );
    let bytes = exchange
        .export(
            Disclosure {
                recording: true,
                ..Disclosure::default()
            },
            Limits::default(),
        )
        .unwrap();
    let imported = Exchange::import(&bytes, Limits::default()).unwrap();
    let recording = imported.recording.unwrap();
    assert!(recording.native_initial.is_none());
    assert!(
        !recording
            .events
            .iter()
            .any(|event| matches!(event.kind, Event::Input { .. }))
    );
    assert!(imported.redactions.input && imported.redactions.native_snapshots);
}

#[test]
fn integrity_version_length_and_budgets_fail_closed() {
    let bytes = Exchange::new(size())
        .export(Disclosure::default(), Limits::default())
        .unwrap();
    for offset in [8, 12, 20, bytes.len() - 1] {
        let mut damaged = bytes.clone();
        damaged[offset] ^= 1;
        assert!(Exchange::import(&damaged, Limits::default()).is_err());
    }
    let mut trailing = bytes.clone();
    trailing.push(0);
    assert!(Exchange::import(&trailing, Limits::default()).is_err());
    assert!(Exchange::import(&bytes[..bytes.len() - 1], Limits::default()).is_err());
    let limits = Limits {
        max_bytes: bytes.len() - 1,
        ..Limits::default()
    };
    assert!(Exchange::import(&bytes, limits).is_err());
    assert!(
        Exchange::new(size())
            .export(Disclosure::default(), limits)
            .is_err()
    );
}

#[test]
fn image_pixels_and_annotation_ranges_are_validated_without_decoding_native_state() {
    let resource = crate::ImageResource {
        id: 7,
        generation: 9,
        width: 1,
        height: 1,
        format: "rgba",
        pixels: &[1, 2, 3, 4],
    };
    let placement = crate::ImagePlacement {
        image_id: resource.id,
        generation: resource.generation,
        layer: "above_text",
        column: -1,
        width: 32,
        height: 24,
        source_width: 1,
        source_height: 1,
        placement_id: 1,
        z: 0,
        row: 0,
        offset_x: 0,
        offset_y: 0,
        source_x: 0,
        source_y: 0,
    };
    let image = Image::capture(&resource, &[placement], Limits::default()).unwrap();
    let mut exchange = Exchange::new(size());
    exchange.annotations.push(Annotation {
        id: "image".into(),
        text: "pixel".into(),
        target: AnnotationTarget::Image { key: image.key },
    });
    exchange.images.push(image);
    let bytes = exchange.export(content(), Limits::default()).unwrap();
    let mut imported = Exchange::import(&bytes, Limits::default()).unwrap();
    assert_eq!(imported.images[0].pixels, [1, 2, 3, 4]);
    imported.images[0].placements[0].source_x = u32::MAX;
    assert!(imported.validate(Limits::default()).is_err());
    imported.images[0].placements[0].source_x = 0;
    imported.images[0].placements[0].layer = "unknown".into();
    assert!(imported.validate(Limits::default()).is_err());
    imported.images[0].placements[0].layer = "above_text".into();
    imported.images[0].width = 2;
    assert!(imported.validate(Limits::default()).is_err());
    let reference = Reference {
        document: uuid::Uuid::new_v4(),
        sequence: 1,
    };
    let mut exchange = Exchange::new(size());
    exchange.commands.push(Command {
        reference,
        command_id: 1,
        protocol: crate::ShellProtocol::Osc133,
        boundary: document::Boundary::Completed,
        exit_code: Some(0),
        output: Output::Available("é".into()),
        screen: Screen::Unavailable(document::Unavailable::Disabled),
    });
    exchange.annotations.push(Annotation {
        id: "split utf8".into(),
        text: "invalid".into(),
        target: AnnotationTarget::Command {
            reference,
            range: Some(0..1),
        },
    });
    assert!(exchange.validate(Limits::default()).is_err());
}

#[test]
fn portable_replay_rejects_oversized_resizes_and_unordered_events() {
    let mut recording = Recording {
        initial_size: size(),
        initial_ansi: String::new(),
        events: vec![
            RecordedEvent {
                at: Duration::ZERO,
                kind: Event::Started,
            },
            RecordedEvent {
                at: Duration::from_secs(1),
                kind: Event::Resize {
                    size: crate::recording::Size {
                        columns: 100,
                        ..size()
                    },
                },
            },
            RecordedEvent {
                at: Duration::from_secs(2),
                kind: Event::Stopped,
            },
        ],
        native_initial: None,
        retention_stop: None,
    };
    let limits = Limits {
        max_columns: 80,
        ..Limits::default()
    };
    assert!(recording.replay(Duration::MAX, options(), limits).is_err());
    recording.events[1].kind = Event::Output {
        bytes: b"visible".to_vec(),
    };
    recording.events[1].at = Duration::from_secs(3);
    assert!(
        recording
            .replay(Duration::MAX, options(), Limits::default())
            .is_err()
    );
}

#[test]
fn native_initial_state_preserves_pending_vt_parser_only_with_host_trust() {
    let mut session = Session::replay(options()).unwrap();
    session.feed(b"\x1b[31").unwrap();
    session
        .start_recording(crate::recording::Options::default())
        .unwrap();
    session.feed(b"mred").unwrap();
    let source = session.stop_recording().unwrap();
    let disclosure = Disclosure {
        recording: true,
        native_snapshots: true,
        ..Disclosure::default()
    };
    let exchange = Exchange::capture(
        size(),
        Some(&source),
        None,
        None,
        disclosure,
        Limits::default(),
    )
    .unwrap();
    let bytes = exchange.export(disclosure, Limits::default()).unwrap();
    let imported = Exchange::import(&bytes, Limits::default()).unwrap();
    let recording = imported.recording.unwrap();
    let native = recording
        .replay_with_native_trust(Duration::MAX, options(), true, Limits::default())
        .unwrap();
    assert_eq!(native.session.screen_text().unwrap(), "red");
    let portable = recording
        .replay(Duration::MAX, options(), Limits::default())
        .unwrap();
    assert_eq!(portable.session.screen_text().unwrap(), "mred");
}

#[test]
fn imported_replay_cannot_load_host_images_with_live_session_grants() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use std::io::Write;

    let media: &[char] = if cfg!(target_os = "linux") {
        &['f', 't', 's']
    } else {
        &['f']
    };
    for medium in media {
        // Linux POSIX shared-memory names map to private files in /dev/shm.
        // Both fixtures contain only this test's three-byte RGB pixel.
        let mut file = if *medium == 's' {
            tempfile::Builder::new()
                .prefix("terminal-engine-test-")
                .tempfile_in("/dev/shm")
                .unwrap()
        } else {
            tempfile::Builder::new()
                .prefix("tty-graphics-protocol-")
                .tempfile()
                .unwrap()
        };
        file.write_all(&[12, 34, 56]).unwrap();
        let name = if *medium == 's' {
            format!("/{}", file.path().file_name().unwrap().to_str().unwrap())
        } else {
            file.path().to_str().unwrap().to_owned()
        };
        let path = STANDARD.encode(name);
        let sequence = format!("\x1b_Ga=t,f=24,s=1,v=1,i=17,t={medium},S=3;{path}\x1b\\");
        let live_options = SessionOptions {
            image_file_access: true,
            image_temp_file_access: true,
            image_shared_memory_access: true,
            ..options()
        };
        // Prove each native transport reads the fixture before testing denial.
        let mut live = Session::replay(live_options.clone()).unwrap();
        live.feed(sequence.as_bytes()).unwrap();
        assert_eq!(
            live.with_image(17, |image| image.pixels.to_vec())
                .unwrap_or_else(|error| panic!("medium {medium}: {error}")),
            [12, 34, 56]
        );
        // Native temporary-file and shared-memory transfers can unlink their
        // resources. Restore only our fixture before testing restricted replay.
        std::fs::write(file.path(), [12, 34, 56]).unwrap();
        let snapshot = Session::replay(options()).unwrap().snapshot().unwrap();
        let recording = Recording {
            initial_size: size(),
            initial_ansi: sequence.clone(),
            events: vec![
                RecordedEvent {
                    at: Duration::ZERO,
                    kind: Event::Started,
                },
                RecordedEvent {
                    at: Duration::ZERO,
                    kind: Event::Output {
                        bytes: sequence.into_bytes(),
                    },
                },
                RecordedEvent {
                    at: Duration::ZERO,
                    kind: Event::Stopped,
                },
            ],
            native_initial: Some(NativeState {
                snapshot,
                continuation: None,
            }),
            retention_stop: None,
        };
        for trust_native in [false, true] {
            let replay = recording
                .replay_with_native_trust(
                    Duration::MAX,
                    live_options.clone(),
                    trust_native,
                    Limits::default(),
                )
                .unwrap();
            assert!(
                replay.session.with_image(17, |_| ()).is_err(),
                "medium {medium}, native trust {trust_native}"
            );
            assert_eq!(std::fs::read(file.path()).unwrap(), [12, 34, 56]);
        }
    }
}

#[test]
fn external_recording_pixels_require_disclosure_and_never_reopen_the_file() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), [18, 90, 75]).unwrap();
    let name = STANDARD.encode(file.path().as_os_str().as_encoded_bytes());
    let sequence = format!("\x1b_Ga=T,f=24,s=1,v=1,i=17,t=f,S=3;{name}\x1b\\");
    let live = SessionOptions {
        image_file_access: true,
        ..options()
    };
    let mut session = Session::replay(live.clone()).unwrap();
    session
        .start_recording(crate::recording::Options::default())
        .unwrap();
    session.feed(sequence.as_bytes()).unwrap();
    let recording = session.stop_recording().unwrap();
    std::fs::write(file.path(), [1, 2, 3]).unwrap();
    let limits = Limits::default();
    let restricted = Disclosure {
        images: false,
        ..content()
    };
    for (capture, export, visible) in [
        (content(), content(), true),
        (restricted, content(), false),
        (content(), restricted, false),
    ] {
        let exchange =
            Exchange::capture(size(), Some(&recording), None, None, capture, limits).unwrap();
        let bytes = exchange.export(export, limits).unwrap();
        let imported = Exchange::import(&bytes, limits).unwrap();
        assert_eq!(imported.redactions.images, !visible);
        let recording = imported.recording.unwrap();
        let replay = recording
            .replay(Duration::MAX, live.clone(), limits)
            .unwrap();
        let pixels = replay.session.with_image(17, |image| image.pixels.to_vec());
        if visible {
            assert_eq!(pixels.unwrap(), [18, 90, 75]);
            assert!(
                recording
                    .replay(
                        Duration::MAX,
                        live.clone(),
                        Limits {
                            max_image_bytes: 2,
                            ..limits
                        }
                    )
                    .is_err()
            );
        } else {
            assert!(pixels.is_err());
        }
    }
}
