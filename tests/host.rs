//! Boundary contracts for hosts that already own their PTY or remote transport.
#[cfg(feature = "document")]
#[path = "host/reconnect.rs"]
mod reconnect;
#[path = "host/stream.rs"]
mod stream;
use std::{
    cell::RefCell,
    io::{self, Write},
    rc::Rc,
};
use terminal_engine::{AgentStatus, HostTransport, PtySize, Session, SessionMode, SessionOptions};

#[test]
fn first_native_lookup_freezes_handlers_without_preventing_sessions() {
    use libghostty_vt::sys;
    assert_eq!(terminal_engine::unicode::codepoint_width('界'), 2);
    assert!(sys::LOGGER.install(&sys::LogStderr).is_err());
    let mut session = Session::replay(SessionOptions::default()).unwrap();
    session.feed("界".as_bytes()).unwrap();
    assert_eq!(session.frame().unwrap().lines[0].cells[0].width, 2);
}

#[test]
fn configured_session_settings_survive_serialization_and_attachment() {
    use terminal_engine::{ReplyPolicy, SemanticCapture};

    let mut options = SessionOptions::default();
    options.columns = 37;
    options.rows = 5;
    options.cell_width = 8;
    options.cell_height = 16;
    options.shell_integration = false;
    options.identity.term_program = "external-host".into();
    options.semantic_capture = SemanticCapture::Full;
    options.reply_policy = ReplyPolicy::Disabled;
    options.image_storage_limit = 4096;
    options.scrollback_max_bytes = Some(8192);
    options.scrollback_max_lines = Some(32);
    options.event_retention = Some(7);
    options.clipboard_read = true;
    options.clipboard_write = true;
    options.image_file_access = true;
    options.image_temp_file_access = true;
    options.image_shared_memory_access = true;
    let encoded = serde_json::to_value(&options).unwrap();
    assert_eq!(encoded["reply_policy"], "disabled");
    assert_eq!(encoded["semantic_capture"], "full");
    assert_eq!(encoded["identity"]["term_program"], "external-host");
    let restored: SessionOptions = serde_json::from_value(encoded.clone()).unwrap();
    assert_eq!(serde_json::to_value(restored.clone()).unwrap(), encoded);
    assert_eq!(restored.image_storage_limit, 4096);
    assert_eq!(restored.scrollback_max_bytes, Some(8192));
    assert_eq!(restored.scrollback_max_lines, Some(32));
    assert_eq!(restored.event_retention, Some(7));
    assert!(restored.clipboard_read && restored.clipboard_write);
    assert!(restored.image_file_access);
    assert!(restored.image_temp_file_access);
    assert!(restored.image_shared_memory_access);

    let host = Host::default();
    let mut session = Session::attach(restored, host.clone()).unwrap();
    let info = session.info();
    assert_eq!((info.columns, info.rows), (37, 5));
    assert_eq!((info.cell_width, info.cell_height), (8, 16));
    session.feed(b"\x1b[6n").unwrap();
    assert!(host.bytes.borrow().is_empty());
}

#[derive(Clone, Default)]
struct Host {
    bytes: Rc<RefCell<Vec<u8>>>,
    sizes: Rc<RefCell<Vec<PtySize>>>,
}

impl Write for Host {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.bytes.borrow_mut().write(bytes)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl HostTransport for Host {
    fn resize(&mut self, size: PtySize) -> io::Result<()> {
        if size.columns > 100 {
            return Err(io::Error::other("remote grid rejected"));
        }
        self.sizes.borrow_mut().push(size);
        Ok(())
    }
}

#[cfg(feature = "recording")]
#[test]
fn recording_distinguishes_accepted_input_from_terminal_replies() -> terminal_engine::Result<()> {
    use std::time::Duration;
    use terminal_engine::recording::{Event, Options, Playback};
    for record_input in [false, true] {
        let host = Host::default();
        let mut session = Session::attach(SessionOptions::default(), host.clone())?;
        session.start_recording({
            let mut options: Options = Default::default();
            options.record_input = record_input;
            options.checkpoint_interval = Duration::ZERO;
            options
        })?;
        session.send(b"private")?;
        session.feed(b"\x1b[6n\x1b[?2004h")?;
        session.paste(b"example")?;
        assert_eq!(
            session.resize(101, 4, 10, 12).unwrap_err().kind(),
            terminal_engine::ErrorKind::Io(io::ErrorKind::Other)
        );
        session.resize(25, 4, 10, 12)?;
        session.feed(b"only output")?;
        session.finish_attached(7)?;
        assert!(session.send(b"undelivered").is_err());
        let recording = session.stop_recording().unwrap();
        let mut input = vec![];
        for event in recording.events() {
            if let Event::Input { bytes } = &event.kind {
                input.extend_from_slice(bytes);
            }
        }
        let expected: &[u8] = if record_input {
            b"private\x1b[200~example\x1b[201~"
        } else {
            b""
        };
        assert_eq!(input, expected);
        let duration = recording.duration();
        let mut playback = Playback::new(recording, SessionOptions::default())?;
        playback.seek(duration)?;
        assert_eq!(playback.exit_code(), Some(7));
        assert_eq!(playback.session().info().columns, 25);
        assert_eq!(
            playback.session().read("screen", "plain")?.trim(),
            "only output"
        );
        assert_eq!(
            host.bytes.borrow().as_slice(),
            b"private\x1b[1;1R\x1b[200~example\x1b[201~"
        );
    }
    Ok(())
}

#[test]
fn fragmented_reports_obey_terma_boundaries_and_preserve_reply_order() {
    let host = Host::default();
    let mut session = Session::attach(SessionOptions::default(), host.clone()).unwrap();
    let mut observer = session.view().unwrap();
    session.send(b"before").unwrap();
    for byte in b"\x1b]3008;start=ui;type=app\x1b\\\x1b]26;CodeAgent=tool;Status=running\x07\x1b[6n"
    {
        session.feed(std::slice::from_ref(byte)).unwrap();
    }
    let state = session.intelligence();
    let agent = state.agent.as_ref().unwrap();
    assert_eq!(agent.status, Some(AgentStatus::Running));
    assert_eq!(agent.context_id.as_deref(), Some("ui"));
    assert!(!state.replay);
    session
        .feed(b"\x1b]26;Status=error\x1b[0m\x1b]3008;end=ui\x18\x1b]3008;end=ui\x1b")
        .unwrap();
    assert_eq!(session.intelligence(), state);
    session.feed(b"\\\x1b[?2004h").unwrap();
    assert!(session.intelligence().contexts.is_empty());
    assert!(session.intelligence().agent.is_none());
    session.paste(b"after").unwrap();
    observer.frame().unwrap();
    assert_eq!(
        host.bytes.borrow().as_slice(),
        b"before\x1b[1;1R\x1b[200~after\x1b[201~"
    );
}

#[test]
fn rejected_resize_and_snapshot_cannot_transfer_process_ownership() {
    let host = Host::default();
    let mut session = Session::attach(SessionOptions::default(), host.clone()).unwrap();
    session.resize(25, 4, 10, 12).unwrap();
    assert_eq!(
        session.resize(101, 4, 10, 12).unwrap_err().kind(),
        terminal_engine::ErrorKind::Io(io::ErrorKind::Other)
    );
    assert_eq!(session.info().columns, 25);
    assert_eq!(host.sizes.borrow().last().unwrap().width, 250);
    session.feed(b"retained\x1b]133;D;7\x07").unwrap();
    let checkpoint = session.snapshot().unwrap();
    let mut replay = Session::restore(&checkpoint, SessionOptions::default()).unwrap();
    assert_ne!(session.id(), replay.id());
    assert_eq!(replay.mode(), SessionMode::Replay);
    assert_eq!(replay.info().columns, 25);
    assert!(replay.read("screen", "plain").unwrap().contains("retained"));
    assert!(replay.intelligence().last_command.is_none());
    assert!(replay.send(b"ignored").is_err());
    replay.feed(b"\x1b[6n").unwrap();
    assert!(replay.finish_attached(0).is_err());
    assert_eq!(session.mode(), SessionMode::Attached);
    assert!(!session.output_drained());
    assert_eq!(
        session.intelligence().last_command.unwrap().exit_code,
        Some(7)
    );
    session.finish_attached(23).unwrap();
    assert!(session.finish_attached(0).is_err());
    assert!(session.output_drained() && !session.is_alive());
    assert_eq!(session.intelligence().process.unwrap().exit_code, 23);
    assert!(session.feed(b"late").is_err());
    assert!(session.key("enter").is_err());
    session.resize(26, 4, 10, 12).unwrap();
    assert_eq!(host.sizes.borrow().last().unwrap().columns, 25);
    assert!(host.bytes.borrow().is_empty());
}

#[test]
fn attached_termination_preserves_status_and_seals_the_transport() {
    use terminal_engine::ProcessTermination;

    for termination in [
        ProcessTermination::Exited { code: -1 },
        ProcessTermination::Exited { code: 255 },
        ProcessTermination::Signaled {
            signal: 11,
            core_dumped: true,
        },
        ProcessTermination::WaitFailed { errno: Some(10) },
        ProcessTermination::WaitFailed { errno: None },
    ] {
        let host = Host::default();
        let mut session = Session::attach(SessionOptions::default(), host.clone()).unwrap();
        assert_eq!(session.termination(), None);
        session.feed(b"final output").unwrap();
        session
            .finish_attached_with_termination(termination)
            .unwrap();
        assert_eq!(session.termination(), Some(termination));
        assert_eq!(session.info().exit_code, Some(termination.exit_code()));
        assert_eq!(
            session.intelligence().process.unwrap().exit_code,
            termination.exit_code()
        );
        assert!(!session.is_alive());
        assert!(session.output_drained());
        assert!(
            session
                .read("screen", "plain")
                .unwrap()
                .contains("final output")
        );
        assert!(session.feed(b"late output").is_err());
        assert!(session.send(b"late input").is_err());
        assert!(host.bytes.borrow().is_empty());
        assert!(session.finish_attached(0).is_err());
        assert_eq!(session.termination(), Some(termination));
    }
}
