use super::{Condition, Error, Observation, Poll, Wait};
use crate::{HostTransport, PtySize, Scheduler, Session, SessionId, SessionOptions};
use std::{
    io::{self, Write},
    time::Duration,
};

struct Host;

impl Write for Host {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl HostTransport for Host {
    fn resize(&mut self, _: PtySize) -> io::Result<()> {
        Ok(())
    }
}

fn attached(scheduler: &mut Scheduler) -> SessionId {
    scheduler
        .insert(Session::attach(SessionOptions::default(), Host).unwrap())
        .unwrap()
}

fn feed(scheduler: &mut Scheduler, id: SessionId, bytes: &[u8]) {
    scheduler
        .with_session(id, |session| session.feed(bytes))
        .unwrap()
        .1
        .unwrap();
}

fn matched(wait: &Wait, scheduler: &Scheduler) -> Observation {
    match wait.poll(scheduler).unwrap() {
        Poll::Matched(observation) => observation,
        Poll::Pending { .. } => panic!("condition did not match"),
    }
}

#[test]
fn host_text_wait_is_nonblocking_and_requires_fresh_output_after_input() {
    let mut scheduler = Scheduler::default();
    let id = attached(&mut scheduler);
    feed(&mut scheduler, id, b"old ready");
    let wait = Wait::after_input(
        &mut scheduler,
        id,
        Condition::VisibleText("new ready".into()),
        Duration::from_secs(1),
        |session| session.send(b"command\r"),
    )
    .unwrap();
    assert!(matches!(wait.poll(&scheduler), Ok(Poll::Pending { .. })));
    feed(&mut scheduler, id, b"\r\x1b[2Knew ready");
    let observation = matched(&wait, &scheduler);
    assert!(observation.visible_text.contains("new ready"));
    assert!(!observation.visible_text.contains("old ready"));
    assert_eq!(
        observation.session.revision,
        scheduler.session(id).unwrap().revision()
    );
}

#[test]
fn visible_text_matches_the_viewport_not_the_hidden_active_screen() {
    let mut scheduler = Scheduler::default();
    let session = Session::replay(SessionOptions {
        columns: 20,
        rows: 2,
        ..SessionOptions::default()
    })
    .unwrap();
    let id = scheduler.insert(session).unwrap();
    feed(&mut scheduler, id, b"old-marker\r\nmiddle\r\nnew-marker");
    let wait = Wait::new(
        &scheduler,
        id,
        Condition::VisibleText("old-marker".into()),
        Duration::from_secs(1),
    )
    .unwrap();
    assert!(matches!(wait.poll(&scheduler), Ok(Poll::Pending { .. })));
    scheduler
        .with_session(id, |session| session.scroll(crate::ScrollNavigation::Top))
        .unwrap()
        .1
        .unwrap();
    let observation = matched(&wait, &scheduler);
    assert!(observation.visible_text.contains("old-marker"));
    assert!(!observation.visible_text.contains("new-marker"));
}

#[test]
fn prompt_wait_does_not_reuse_a_stale_prompt_after_input() {
    let mut scheduler = Scheduler::default();
    let id = attached(&mut scheduler);
    feed(&mut scheduler, id, b"\x1b]133;A\x07> \x1b]133;B\x07");
    let current = Wait::new(&scheduler, id, Condition::Prompt, Duration::from_secs(1)).unwrap();
    matched(&current, &scheduler);
    let wait = Wait::after_input(
        &mut scheduler,
        id,
        Condition::Prompt,
        Duration::from_secs(1),
        |session| session.send(b"command\r"),
    )
    .unwrap();
    feed(&mut scheduler, id, b"unrelated output");
    assert!(matches!(wait.poll(&scheduler), Ok(Poll::Pending { .. })));
    feed(
        &mut scheduler,
        id,
        b"\x1b]133;C\x07done\r\n\x1b]133;D;0\x07\x1b]133;A\x07> \x1b]133;B\x07",
    );
    matched(&wait, &scheduler);
}

#[test]
fn delayed_input_marker_does_not_reuse_the_prompt_that_preceded_input() {
    let mut scheduler = Scheduler::default();
    let id = attached(&mut scheduler);
    feed(&mut scheduler, id, b"\x1b]133;A\x07> ");
    let wait = Wait::after_input(
        &mut scheduler,
        id,
        Condition::Prompt,
        Duration::from_secs(1),
        |session| session.send(b"command\r"),
    )
    .unwrap();
    feed(&mut scheduler, id, b"\x1b]133;B\x07");
    assert!(matches!(wait.poll(&scheduler), Ok(Poll::Pending { .. })));
    feed(
        &mut scheduler,
        id,
        b"\x1b]133;C\x07done\r\n\x1b]133;D;0\x07\x1b]133;A\x07> \x1b]133;B\x07",
    );
    matched(&wait, &scheduler);
}

#[test]
fn expired_input_wait_does_not_submit_input() {
    let mut scheduler = Scheduler::default();
    let id = attached(&mut scheduler);
    let called = std::cell::Cell::new(false);
    let result = Wait::after_input(
        &mut scheduler,
        id,
        Condition::Prompt,
        Duration::ZERO,
        |_| {
            called.set(true);
            Ok(())
        },
    );
    assert!(matches!(result, Err(Error::TimedOut)));
    assert!(!called.get());
}

#[test]
fn idle_uses_output_time_including_replay_not_resize_or_input() {
    let mut scheduler = Scheduler::default();
    let id = scheduler
        .insert(Session::replay(SessionOptions::default()).unwrap())
        .unwrap();
    feed(&mut scheduler, id, b"output");
    let output = scheduler.session(id).unwrap().last_output_at().unwrap();
    let quiet = Duration::from_millis(20);
    let wait = Wait::new(
        &scheduler,
        id,
        Condition::Idle(quiet),
        Duration::from_secs(1),
    )
    .unwrap();
    scheduler
        .with_session(id, |session| session.resize(100, 30, 8, 16))
        .unwrap()
        .1
        .unwrap();
    assert_eq!(
        scheduler.session(id).unwrap().last_output_at(),
        Some(output)
    );
    assert!(matches!(
        wait.poll_at(&scheduler, output + quiet - Duration::from_nanos(1)),
        Ok(Poll::Pending { deadline }) if deadline == output + quiet
    ));
    assert!(matches!(
        wait.poll_at(&scheduler, output + quiet),
        Ok(Poll::Matched(_))
    ));
    feed(&mut scheduler, id, b"more");
    let newer = scheduler.session(id).unwrap().last_output_at().unwrap();
    assert!(matches!(
        wait.poll_at(&scheduler, newer + quiet - Duration::from_nanos(1)),
        Ok(Poll::Pending { deadline }) if deadline == newer + quiet
    ));

    let host = attached(&mut scheduler);
    let wait = Wait::after_input(
        &mut scheduler,
        host,
        Condition::Idle(quiet),
        Duration::from_secs(1),
        |session| session.send(b"input"),
    )
    .unwrap();
    let since = wait.input.as_ref().unwrap().started;
    assert!(matches!(
        wait.poll_at(&scheduler, since + quiet),
        Ok(Poll::Matched(_))
    ));
}

#[test]
fn replay_is_not_exit_and_host_exit_keeps_final_text() {
    let mut scheduler = Scheduler::default();
    let replay = scheduler
        .insert(Session::replay(SessionOptions::default()).unwrap())
        .unwrap();
    let wait = Wait::new(
        &scheduler,
        replay,
        Condition::Exited,
        Duration::from_secs(1),
    )
    .unwrap();
    assert!(matches!(wait.poll(&scheduler), Ok(Poll::Pending { .. })));
    let id = attached(&mut scheduler);
    let wait = Wait::new(&scheduler, id, Condition::Exited, Duration::from_secs(1)).unwrap();
    feed(&mut scheduler, id, b"final output");
    scheduler
        .with_session(id, |session| session.finish_attached(7))
        .unwrap()
        .1
        .unwrap();
    let observation = matched(&wait, &scheduler);
    assert_eq!(observation.session.exit_code, Some(7));
    assert!(observation.output_drained);
    assert!(observation.visible_text.contains("final output"));
}

#[test]
fn revision_wait_after_input_excludes_the_input_revision() {
    let mut scheduler = Scheduler::default();
    let id = attached(&mut scheduler);
    let before = scheduler.session(id).unwrap().revision();
    let wait = Wait::after_input(
        &mut scheduler,
        id,
        Condition::RevisionChanged(before),
        Duration::from_secs(1),
        |session| session.send(b"input"),
    )
    .unwrap();
    assert!(matches!(wait.poll(&scheduler), Ok(Poll::Pending { .. })));
    feed(&mut scheduler, id, b"response");
    matched(&wait, &scheduler);
}

#[test]
fn driver_failure_keeps_its_typed_cause_and_error_source() {
    let mut scheduler = Scheduler::default();
    let id = attached(&mut scheduler);
    let wait = Wait::new(&scheduler, id, Condition::Prompt, Duration::from_secs(1)).unwrap();
    let cause = crate::Error::from("host stopped");
    let error = wait
        .run(&mut scheduler, |_, _| Err(cause.clone()))
        .unwrap_err();
    assert!(matches!(&error, Error::Driver(error) if error == &cause));
    assert_eq!(
        std::error::Error::source(&error).unwrap().to_string(),
        cause.to_string()
    );
}

#[test]
fn driver_delivers_other_sessions_updates_and_host_requests() {
    let mut scheduler = Scheduler::default();
    let target = attached(&mut scheduler);
    let other = attached(&mut scheduler);
    let wake = scheduler.wake_handle();
    let (send, receive) = std::sync::mpsc::channel();
    let wait = Wait::new(
        &scheduler,
        target,
        Condition::VisibleText("host response".into()),
        Duration::from_secs(1),
    )
    .unwrap();
    let producer = std::thread::spawn(move || {
        send.send(b"host response".as_slice()).unwrap();
        wake.wake();
    });
    let mut delivered = Vec::new();
    let observation = wait
        .run(&mut scheduler, |scheduler, updates| {
            delivered.extend(updates.iter().map(|update| update.id));
            for bytes in receive.try_iter() {
                scheduler
                    .with_session(target, |session| session.feed(bytes))
                    .unwrap()
                    .1?;
            }
            Ok(())
        })
        .unwrap();
    producer.join().unwrap();
    assert!(delivered.contains(&target));
    assert!(delivered.contains(&other));
    assert!(observation.visible_text.contains("host response"));
}

#[test]
fn cancellation_wakes_a_driver_without_output_or_sleeping() {
    let mut scheduler = Scheduler::default();
    let id = attached(&mut scheduler);
    let wait = Wait::new(
        &scheduler,
        id,
        Condition::VisibleText("never".into()),
        Duration::from_secs(1),
    )
    .unwrap();
    let cancel = wait.cancellation_handle();
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    let producer = std::thread::spawn(move || {
        receive.recv().unwrap();
        cancel.cancel();
    });
    let mut signal = Some(send);
    let result = wait.run(&mut scheduler, |_, _| {
        if let Some(send) = signal.take() {
            send.send(()).unwrap();
        }
        Ok(())
    });
    producer.join().unwrap();
    assert!(matches!(result, Err(Error::Cancelled)));
}

#[test]
fn timeout_cancel_and_removed_session_are_terminal_errors() {
    let mut scheduler = Scheduler::default();
    let id = attached(&mut scheduler);
    let wait = Wait::new(&scheduler, id, Condition::Prompt, Duration::from_secs(1)).unwrap();
    assert!(matches!(
        wait.poll_at(&scheduler, wait.deadline()),
        Err(Error::TimedOut)
    ));
    scheduler.remove(id).unwrap();
    assert!(matches!(wait.poll(&scheduler), Err(Error::MissingSession(missing)) if missing == id));
    wait.cancellation_handle().cancel();
    assert!(matches!(wait.poll(&scheduler), Err(Error::Cancelled)));
    assert!(matches!(
        Wait::new(&scheduler, id, Condition::Prompt, Duration::from_secs(1)),
        Err(Error::MissingSession(missing)) if missing == id
    ));
}

#[cfg(all(feature = "pty", unix))]
#[test]
fn real_pty_exit_wait_drains_bounded_output_before_observation() {
    use crate::SchedulerConfig;
    use std::{num::NonZeroUsize, process::Command};

    let mut scheduler = Scheduler::new(SchedulerConfig {
        bytes_per_session: NonZeroUsize::new(1).unwrap(),
        ..SchedulerConfig::default()
    });
    let mut command = Command::new("/bin/sh");
    command.args(["-c", "i=0; while [ \"$i\" -lt 4000 ]; do printf 'line\\n'; i=$((i+1)); done; IFS= read -r ignored; printf final-marker; exit 7"]);
    let id = scheduler
        .spawn_command(SessionOptions::default(), command)
        .unwrap();
    let wait = Wait::new(&scheduler, id, Condition::Exited, Duration::from_secs(3)).unwrap();
    let mut output_turns = 0;
    let mut gate_sent = false;
    let observation = wait
        .run(&mut scheduler, |scheduler, updates| {
            let turns = updates
                .iter()
                .filter(|update| update.id == id && update.bytes_consumed != 0)
                .count();
            output_turns += turns;
            if turns != 0 && !gate_sent {
                // Final output cannot exist in the first serviced buffer.
                scheduler
                    .with_session(id, |session| session.send(b"\n"))
                    .unwrap()
                    .1?;
                gate_sent = true;
            }
            Ok(())
        })
        .unwrap();
    assert!(output_turns > 1);
    assert_eq!(observation.session.exit_code, Some(7));
    assert!(observation.output_drained);
    assert!(observation.visible_text.contains("final-marker"));
}

#[cfg(all(feature = "pty", unix))]
#[test]
fn real_pty_input_wait_returns_the_new_response() {
    use std::process::Command;

    let mut scheduler = Scheduler::default();
    let mut command = Command::new("/bin/sh");
    command.args([
        "-c",
        "printf 'ready\\n'; IFS= read -r answer; printf 'reply:%s' \"$answer\"",
    ]);
    let id = scheduler
        .spawn_command(SessionOptions::default(), command)
        .unwrap();
    Wait::new(
        &scheduler,
        id,
        Condition::VisibleText("ready".into()),
        Duration::from_secs(3),
    )
    .unwrap()
    .run(&mut scheduler, |_, _| Ok(()))
    .unwrap();
    let wait = Wait::after_input(
        &mut scheduler,
        id,
        Condition::VisibleText("reply:hello".into()),
        Duration::from_secs(3),
        |session| session.send(b"hello\n"),
    )
    .unwrap();
    let observation = wait.run(&mut scheduler, |_, _| Ok(())).unwrap();
    assert!(observation.visible_text.contains("reply:hello"));
}
