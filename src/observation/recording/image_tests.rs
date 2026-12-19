use super::*;
use crate::{AcquiredImage, ImageTransfer, Session, SessionOptions};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::io::Write;

fn options() -> SessionOptions {
    SessionOptions {
        columns: 8,
        rows: 2,
        cell_width: 1,
        cell_height: 1,
        image_file_access: true,
        image_temp_file_access: true,
        image_shared_memory_access: true,
        ..SessionOptions::default()
    }
}

fn file_command(path: &str, medium: char, id: u32) -> Vec<u8> {
    format!(
        "\x1b_Ga=t,f=24,s=1,v=1,i={id},t={medium},S=3,q=2;{}\x1b\\",
        STANDARD.encode(path)
    )
    .into_bytes()
}

#[derive(Clone, Default)]
struct QueryHost(std::rc::Rc<std::cell::RefCell<Vec<u8>>>);

impl Write for QueryHost {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.borrow_mut().write(bytes)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl crate::HostTransport for QueryHost {
    fn resize(&mut self, _: crate::PtySize) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(target_os = "linux")]
#[test]
fn image_queries_follow_live_grants_and_isolate_replayed_host_resources() {
    for medium in ['f', 't', 's'] {
        for (allowed, storage) in [(false, 4096), (true, 4096), (true, 0)] {
            for fragmented in [false, true] {
                let mut file = if medium == 's' {
                    tempfile::Builder::new()
                        .prefix("terminal-engine-query-")
                        .tempfile_in("/dev/shm")
                        .unwrap()
                } else {
                    tempfile::Builder::new()
                        .prefix("tty-graphics-protocol-")
                        .tempfile()
                        .unwrap()
                };
                file.write_all(&[12, 34, 56]).unwrap();
                let path = if medium == 's' {
                    format!("/{}", file.path().file_name().unwrap().to_str().unwrap())
                } else {
                    file.path().to_str().unwrap().to_owned()
                };
                let command = format!(
                    "\x1b_Ga=q,f=24,s=1,v=1,i=17,t={medium},S=3;{}\x1b\\",
                    STANDARD.encode(path)
                );
                let host = QueryHost::default();
                let mut session = Session::attach(
                    SessionOptions {
                        image_storage_limit: storage,
                        image_file_access: allowed,
                        image_temp_file_access: allowed,
                        image_shared_memory_access: allowed,
                        ..options()
                    },
                    host.clone(),
                )
                .unwrap();
                session.set_image_decode_tracking(true);
                let view = session.view().unwrap();
                // ESC completes the APC, before the final backslash arrives.
                let split = if fragmented { command.len() - 2 } else { 0 };
                session.feed(&command.as_bytes()[..split]).unwrap();
                session
                    .feed_with_images(&command.as_bytes()[split..], &[])
                    .unwrap();
                let denied: &[u8] = if storage == 0 {
                    b""
                } else {
                    b"\x1b_Gi=17;EINVAL: unsupported medium\x1b\\"
                };
                assert_eq!(host.0.borrow().as_slice(), denied);
                assert_eq!(std::fs::read(file.path()).unwrap(), [12, 34, 56]);

                host.0.borrow_mut().clear();
                session.feed(command.as_bytes()).unwrap();
                let supported = allowed && storage != 0;
                let expected: &[u8] = if supported {
                    b"\x1b_Gi=17;OK\x1b\\"
                } else {
                    denied
                };
                assert_eq!(host.0.borrow().as_slice(), expected);
                assert_eq!(file.path().exists(), !supported || medium == 'f');
                if !supported || medium == 'f' {
                    assert_eq!(std::fs::read(file.path()).unwrap(), [12, 34, 56]);
                }
                assert!(session.with_image(17, |_| ()).is_err());
                assert!(view.with_image(17, |_| ()).is_err());
                assert_eq!(session.image_decode_stats().unwrap().images, 0);
                assert_eq!(session.memory_usage().unwrap().native_image_bytes(), 0);
                let capabilities = session.graphics_capabilities().unwrap();
                let granted = match medium {
                    'f' => capabilities.file_access,
                    't' => capabilities.temp_file_access,
                    's' => capabilities.shared_memory_access,
                    _ => unreachable!(),
                };
                assert_eq!(granted, supported);
            }
        }
    }
}

#[test]
fn direct_graphics_discovery_uses_standard_queries_and_reply_policy() {
    use crate::ReplyPolicy;

    // This is the installed terminal-browser's probe, followed by primary DA.
    const PROBE: &[u8] = b"\x1b_Gi=4207,a=q,t=d,f=24,s=1,v=1;AAAA\x1b\\\x1b[c";
    for storage in [0, 4096] {
        for policy in [
            ReplyPolicy::Native,
            ReplyPolicy::HostManaged,
            ReplyPolicy::Disabled,
        ] {
            for mirrored in [false, true] {
                let host = QueryHost::default();
                let mut session = Session::attach(
                    SessionOptions {
                        image_storage_limit: storage,
                        reply_policy: policy,
                        ..SessionOptions::default()
                    },
                    host.clone(),
                )
                .unwrap();
                let _view = mirrored.then(|| session.view().unwrap());
                session.set_image_decode_tracking(true);
                for chunk in PROBE.chunks(7) {
                    session.feed(chunk).unwrap();
                }
                let replies = std::mem::take(&mut *host.0.borrow_mut());
                let supported = session.graphics_capabilities().unwrap().direct;
                assert_eq!(supported, storage != 0);
                if policy == ReplyPolicy::Native {
                    let da = if supported {
                        replies.strip_prefix(b"\x1b_Gi=4207;OK\x1b\\").unwrap()
                    } else {
                        replies.as_slice()
                    };
                    assert!(da.starts_with(b"\x1b[?") && da.ends_with(b"c"));
                    assert!(!da.contains(&b'G'));
                } else {
                    assert!(replies.is_empty());
                }
                assert!(session.with_image(4207, |_| ()).is_err());
                assert_eq!(session.image_decode_stats().unwrap().images, 0);
                assert_eq!(session.memory_usage().unwrap().native_image_bytes(), 0);
            }
        }
    }
}

#[test]
fn isolated_image_queries_validate_direct_pixels_without_replacing_images() {
    let host = QueryHost::default();
    let mut session = Session::attach(options(), host.clone()).unwrap();
    let _view = session.view().unwrap();
    session
        .feed(b"\x1b_Ga=t,f=24,s=1,v=1,i=17,q=2;AQID\x1b\\")
        .unwrap();
    for (pixels, response) in [("BAUG", "OK"), ("BAU=", "EINVAL: invalid data")] {
        let command = format!("\x1b_Ga=q,f=24,s=1,v=1,i=17;{pixels}\x1b\\");
        let split = command.len() - 1;
        session
            .feed_with_images(&command.as_bytes()[..split], &[])
            .unwrap();
        session
            .feed_with_images(&command.as_bytes()[split..], &[])
            .unwrap();
        assert_eq!(
            host.0.borrow().as_slice(),
            format!("\x1b_Gi=17;{response}\x1b\\").as_bytes()
        );
        session
            .with_image(17, |image| assert_eq!(image.pixels, [1, 2, 3]))
            .unwrap();
        host.0.borrow_mut().clear();
    }
}

#[cfg(target_os = "linux")]
#[test]
fn acquired_recording_replays_consumed_media_without_host_access() {
    for medium in ['f', 't', 's'] {
        for checkpoint_interval in [Duration::MAX, Duration::ZERO] {
            let mut file = if medium == 's' {
                tempfile::Builder::new()
                    .prefix("terminal-engine-recording-")
                    .tempfile_in("/dev/shm")
                    .unwrap()
            } else {
                tempfile::Builder::new()
                    .prefix("tty-graphics-protocol-")
                    .tempfile()
                    .unwrap()
            };
            file.write_all(&[12, 34, 56]).unwrap();
            let path = if medium == 's' {
                format!("/{}", file.path().file_name().unwrap().to_str().unwrap())
            } else {
                file.path().to_str().unwrap().to_owned()
            };
            let command = file_command(&path, medium, 17);
            let mut source = Session::replay(options()).unwrap();
            source
                .start_recording(Options {
                    checkpoint_interval,
                    ..Options::default()
                })
                .unwrap();
            let split = command.len() - 2;
            source.feed(&command[..split]).unwrap();
            source.feed(&command[split..]).unwrap();
            source
                .feed(b"\x1b_Ga=t,f=24,s=1,v=1,i=18,q=2;WlBQ\x1b\\")
                .unwrap();
            let recording = source.stop_recording().unwrap();
            assert_eq!(recording.version, 3);
            assert_eq!(
                recording
                    .events
                    .iter()
                    .filter_map(|event| match &event.kind {
                        Event::OutputWithImages { images, .. } => Some(images.len()),
                        _ => None,
                    })
                    .sum::<usize>(),
                1
            );
            if medium == 'f' {
                std::fs::remove_file(file.path()).unwrap();
            }
            assert!(!file.path().exists());
            std::fs::File::create_new(file.path())
                .unwrap()
                .write_all(&[90, 80, 70])
                .unwrap();
            let recording = Recording::from_json(&recording.to_json().unwrap()).unwrap();
            let mut playback = Playback::new(recording, options()).unwrap();
            playback.play();
            playback.advance(Duration::MAX).unwrap();
            for _ in 0..2 {
                playback
                    .session()
                    .with_image(17, |image| assert_eq!(image.pixels, [12, 34, 56]))
                    .unwrap();
                playback
                    .session()
                    .with_image(18, |image| assert_eq!(image.pixels, [90, 80, 80]))
                    .unwrap();
                assert_eq!(std::fs::read(file.path()).unwrap(), [90, 80, 70]);
                playback.seek(Duration::ZERO).unwrap();
                playback.seek(Duration::MAX).unwrap();
            }
        }
    }
}

#[test]
fn recording_keeps_each_acquisition_before_replacement_and_deletion() {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(&[1, 2, 3]).unwrap();
    let command = file_command(file.path().to_str().unwrap(), 'f', 17);
    let mut bytes = command.clone();
    bytes.extend_from_slice(&file_command(file.path().to_str().unwrap(), 'f', 18));
    let mut source = Session::replay(options()).unwrap();
    source
        .start_recording(Options {
            checkpoint_interval: Duration::MAX,
            ..Options::default()
        })
        .unwrap();
    source.feed(&bytes).unwrap();
    source.feed(b"\x1b_Ga=d,d=I,i=17,q=2\x1b\\").unwrap();
    let recording = source.stop_recording().unwrap();
    let Event::OutputWithImages { images, .. } = &recording.events[1].kind else {
        panic!("missing acquisitions")
    };
    assert_eq!(
        images
            .iter()
            .map(|image| image.image.image_id)
            .collect::<Vec<_>>(),
        [17, 18]
    );
    assert!(images[0].offset < images[1].offset);
    drop(file);
    let mut playback = Playback::new(recording, options()).unwrap();
    playback.seek(Duration::MAX).unwrap();
    assert!(playback.session().with_image(17, |_| ()).is_err());
    playback
        .session()
        .with_image(18, |image| assert_eq!(image.pixels, [1, 2, 3]))
        .unwrap();
}

#[test]
fn image_delivery_rejects_bad_pixels_offsets_and_budget_before_applying_output() {
    let image = AcquiredImage {
        image_id: 17,
        image_number: 0,
        width: 1,
        height: 1,
        channels: 3,
        transient: false,
        pixels: vec![1, 2, 3],
    };
    let mut session = Session::replay(options()).unwrap();
    let mut transfer = ImageTransfer { offset: 1, image };
    transfer.image.pixels.pop();
    assert!(
        session
            .feed_with_images(b"text", &[transfer.clone()])
            .is_err()
    );
    transfer.image.pixels.push(3);
    transfer.offset = 5;
    assert!(
        session
            .feed_with_images(b"text", &[transfer.clone()])
            .is_err()
    );
    transfer.offset = 1;
    assert!(
        session
            .feed_with_images(b"text", &[transfer.clone(), transfer.clone()])
            .is_err()
    );
    assert_eq!(session.screen_text().unwrap(), "");
    let mut options = options();
    options.image_storage_limit = 2;
    let mut bounded = Session::replay(options).unwrap();
    assert!(bounded.feed_with_images(b"x", &[transfer]).is_err());
    assert_eq!(bounded.screen_text().unwrap(), "");
}

#[test]
fn recording_retention_rejects_an_image_output_as_one_atomic_event() {
    let mut source = Session::replay(options()).unwrap();
    source.start_recording(Options::default()).unwrap();
    let initial_bytes = source.recording_status().unwrap().retained_heap_bytes;
    source.stop_recording();
    source
        .start_recording_with_limits(
            Options::default(),
            RetentionLimits {
                max_events: 20,
                max_heap_bytes: initial_bytes + 256,
            },
        )
        .unwrap();
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(&vec![11; 3000]).unwrap();
    let command = format!(
        "\x1b_Ga=t,f=24,s=1000,v=1,i=17,t=f,q=2;{}\x1b\\",
        STANDARD.encode(file.path().to_str().unwrap())
    );
    source.feed(command.as_bytes()).unwrap();
    let recording = source.stop_recording().unwrap();
    assert_eq!(
        recording.retention_stop_reason(),
        Some(RetentionLimit::HeapBytes)
    );
    assert_eq!(recording.events.len(), 2);
    let mut playback = Playback::new(recording, options()).unwrap();
    playback.seek(Duration::MAX).unwrap();
    assert!(playback.session().with_image(17, |_| ()).is_err());
}

#[test]
fn image_pixels_require_an_explicit_stream_subscription() {
    use std::{cell::RefCell, rc::Rc};
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(&[12, 34, 56]).unwrap();
    let command = file_command(file.path().to_str().unwrap(), 'f', 17);
    let mut source = Session::replay(options()).unwrap();
    source
        .start_stream(
            crate::stream::Options::default(),
            |event: crate::stream::Event<'_>| {
                assert!(!matches!(event.data, crate::stream::Data::Images { .. }));
                Ok(())
            },
        )
        .unwrap();
    let _private = source.observe_output(|event| {
        assert!(!matches!(event.data, crate::stream::Data::Images { .. }));
    });
    let seen = Rc::new(RefCell::new(Vec::new()));
    let images = Rc::clone(&seen);
    let _public = source.observe_output_with_images(move |event| {
        if let crate::stream::Data::Images {
            output_sequence,
            images,
        } = event.data
        {
            assert_eq!(output_sequence, 1);
            seen.borrow_mut().extend_from_slice(images);
        }
    });
    source.feed(&command).unwrap();
    assert_eq!(images.borrow()[0].image.pixels, [12, 34, 56]);
    source.stop_stream().unwrap();
}
