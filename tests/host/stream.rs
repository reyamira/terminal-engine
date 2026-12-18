use super::*;
use std::time::Instant;
use terminal_engine::{
    ProcessTermination,
    stream::{Data, Event, Options},
};

#[test]
fn stream_observes_accepted_effects_in_order_with_separate_consent() -> terminal_engine::Result<()>
{
    for input in [false, true] {
        for replies in [false, true] {
            let host = Host::default();
            let mut session = Session::attach(SessionOptions::default(), host.clone())?;
            let seen = Rc::new(RefCell::new(Vec::new()));
            let log = seen.clone();
            let at = Instant::now();
            session.start_stream(
                {
                    let mut options: Options = Options::default();
                    options.input = input;
                    options.replies = replies;
                    options.delivery = true;
                    options
                },
                move |event: Event<'_>| {
                    let mut events = log.borrow_mut();
                    assert_eq!(event.sequence, events.len() as u64 + 1);
                    events.push(match event.data {
                        Data::Delivered(7) => "delivered",
                        Data::Input(terminal_engine::stream::InputOrigin::Raw, bytes) => {
                            assert_eq!(bytes, b"private");
                            "input"
                        }
                        Data::Output(bytes) => {
                            assert_eq!(bytes, b"\x1b[6n");
                            assert_eq!(event.at, at);
                            "output"
                        }
                        Data::Reply(bytes) => {
                            assert_eq!(bytes, b"\x1b[1;1R");
                            "reply"
                        }
                        Data::Resize(size) => {
                            assert_eq!(size.width, 250);
                            "resize"
                        }
                        Data::Exit(ProcessTermination::Exited { code: 9 }) => "exit",
                        Data::Drained => "drain",
                        unexpected => panic!("unexpected {unexpected:?}"),
                    });
                    Ok(())
                },
            )?;
            session.send(b"private")?;
            session.report_attached_delivery(7)?;
            session.feed_at(b"\x1b[6n", at)?;
            assert!(session.resize(101, 4, 10, 12).is_err());
            session.resize(25, 4, 10, 12)?;
            session.finish_attached(9)?;
            session.tick()?;
            assert!(session.send(b"not delivered").is_err());
            session.stop_stream()?;
            let mut expected = vec![];
            if input {
                expected.push("input");
            }
            expected.push("delivered");
            expected.push("output");
            if replies {
                expected.push("reply");
            }
            expected.extend(["resize", "exit", "drain"]);
            assert_eq!(*seen.borrow(), expected);
            assert_eq!(&*host.bytes.borrow(), b"private\x1b[1;1R");
        }
    }
    Ok(())
}

#[test]
fn sink_failure_does_not_resend_or_discard_accepted_input() -> terminal_engine::Result<()> {
    let host = Host::default();
    let mut session = Session::attach(SessionOptions::default(), host.clone())?;
    session.start_stream(
        {
            let mut options: Options = Options::default();
            options.input = true;
            options.replies = false;
            options.delivery = false;
            options
        },
        |_: Event<'_>| Err(io::ErrorKind::BrokenPipe.into()),
    )?;
    assert_eq!(
        session.send(b"x").unwrap_err().kind(),
        terminal_engine::ErrorKind::Io(io::ErrorKind::BrokenPipe)
    );
    assert!(!session.is_streaming());
    session.send(b"y")?;
    assert_eq!(&*host.bytes.borrow(), b"xy");
    Ok(())
}

#[test]
fn shell_reports_follow_output_without_leaking_commands() -> terminal_engine::Result<()> {
    let mut session = Session::replay(SessionOptions::default())?;
    let log = Rc::new(RefCell::new(Vec::new()));
    let events = log.clone();
    session.start_stream(Options::default(), move |event: Event<'_>| {
        match event.data {
            Data::Output(_) => events.borrow_mut().push("output"),
            Data::Semantic { data, .. } => {
                assert!(data.get("command").is_none() && data.get("error").is_none());
                events.borrow_mut().push("semantic");
            }
            _ => {}
        }
        Ok(())
    })?;
    session.feed(b"\x1b]133;A\x07")?;
    assert_eq!(*log.borrow(), ["output", "semantic"]);
    Ok(())
}

#[cfg(feature = "pty")]
#[test]
fn owned_delivery_counts_actual_writes_without_input_capture() -> terminal_engine::Result<()> {
    use std::time::Duration;
    let mut cmd = std::process::Command::new("/bin/sh");
    cmd.args(["-c", "read -r line"]);
    let mut session = Session::spawn_command(SessionOptions::default(), cmd)?;
    let (tx, rx) = std::sync::mpsc::channel();
    session.set_waker(std::sync::Arc::new(move || {
        let _ = tx.send(());
    }));
    let total = Rc::new(std::cell::Cell::new(0));
    let seen = total.clone();
    session.start_stream(
        {
            let mut options: Options = Options::default();
            options.delivery = true;
            options
        },
        move |event: Event<'_>| {
            match event.data {
                Data::Delivered(count) => seen.set(seen.get() + count),
                Data::Input(..) => panic!("input capture disabled"),
                _ => {}
            }
            Ok(())
        },
    )?;
    session.send(b"hello\n")?;
    let end = Instant::now() + Duration::from_secs(2);
    while total.get() == 0 {
        rx.recv_timeout(end.saturating_duration_since(Instant::now()))
            .unwrap();
        session.tick()?;
    }
    session.stop_stream()?;
    assert_eq!(total.get(), 6);
    Ok(())
}

#[cfg(feature = "recording")]
#[test]
fn incremental_capture_flushes_binary_output_without_retaining_input() -> terminal_engine::Result<()>
{
    let host = Host::default();
    let dest = Host::default();
    let mut session = Session::attach(SessionOptions::default(), host)?;
    let writer = terminal_engine::stream::JsonLines::new(io::BufWriter::new(dest.clone()));
    session.start_stream(Options::default(), writer)?;
    session.send(b"secret")?;
    session.feed(&[255, 0])?;
    session.stop_stream()?;
    let record: serde_json::Value = serde_json::from_slice(&dest.bytes.borrow())?;
    assert_eq!(record["kind"], "output");
    assert_eq!(record["base64"], "/wA=");
    Ok(())
}
