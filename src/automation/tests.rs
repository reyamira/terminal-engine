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
        b"\x1b]133;A\x07\x1b]133;A;k=c\x07\x1b]133;B\x07",
    );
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
    assert_eq!(
        observation.intelligence.process.as_ref().unwrap().exit_code,
        7
    );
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
    assert_eq!(
        observation.intelligence.process.as_ref().unwrap().exit_code,
        7
    );
    assert!(observation.visible_text.contains("final-marker"));
}

#[cfg(all(feature = "pty", unix))]
#[test]
fn real_pty_exit_wait_finalizes_empty_and_signaled_children() {
    for (script, expected) in [
        ("exit 0", crate::ProcessTermination::Exited { code: 0 }),
        (
            "kill -TERM $$",
            crate::ProcessTermination::Signaled {
                signal: 15,
                core_dumped: false,
            },
        ),
    ] {
        let mut scheduler = Scheduler::default();
        let mut command = std::process::Command::new("/bin/sh");
        command.args(["-c", script]);
        let id = scheduler
            .spawn_command(SessionOptions::default(), command)
            .unwrap();
        let observation = Wait::new(&scheduler, id, Condition::Exited, Duration::from_secs(3))
            .unwrap()
            .run(&mut scheduler, |_, _| Ok(()))
            .unwrap();
        assert_eq!(scheduler.session(id).unwrap().termination(), Some(expected));
        assert!(observation.output_drained);
        assert_eq!(observation.session.exit_code, Some(expected.exit_code()));
        assert_eq!(
            observation.intelligence.process.as_ref().unwrap().exit_code,
            expected.exit_code()
        );
    }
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

#[test]
fn structured_conditions_compose_native_geometry_modes_and_exact_reports() {
    use super::{SignalCondition, TerminalMode};
    let mut scheduler = Scheduler::default();
    let id = attached(&mut scheduler);
    feed(
        &mut scheduler,
        id,
        b"\x1b[?2004h\x1b]133;C\x07\x1b]133;D;7\x07\x1b]133;A\x07",
    );
    let condition = Condition::All(vec![
        Condition::Geometry {
            columns: 80,
            rows: 24,
        },
        Condition::Mode {
            mode: TerminalMode::BracketedPaste,
            enabled: true,
        },
        Condition::SignalAfter {
            after_revision: 0,
            signal: SignalCondition::CommandCompleted { exit_code: Some(7) },
        },
        Condition::Not(Box::new(Condition::Any(Vec::new()))),
    ]);
    let encoded = serde_json::to_string(&condition).unwrap();
    let decoded: Condition = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded, condition);
    let wait = Wait::new(&scheduler, id, decoded, Duration::from_secs(1)).unwrap();
    matched(&wait, &scheduler);
}

#[test]
fn composed_text_wait_does_not_accept_pre_input_occurrences() {
    let mut scheduler = Scheduler::default();
    let id = attached(&mut scheduler);
    feed(&mut scheduler, id, b"ready");
    let wait = Wait::after_input(
        &mut scheduler,
        id,
        Condition::All(vec![
            Condition::VisibleText("ready".into()),
            Condition::Geometry {
                columns: 80,
                rows: 24,
            },
        ]),
        Duration::from_secs(1),
        |session| session.send(b"go\r"),
    )
    .unwrap();
    assert!(matches!(wait.poll(&scheduler), Ok(Poll::Pending { .. })));
    feed(&mut scheduler, id, b"\r\nready");
    matched(&wait, &scheduler);
}

#[test]
fn subscriptions_preserve_transient_shell_events_and_advance_their_cursor() {
    use super::{SignalCondition, Subscription};
    let mut scheduler = Scheduler::default();
    let id = attached(&mut scheduler);
    let mut subscription = Subscription::new(
        &scheduler,
        id,
        Condition::SignalAfter {
            after_revision: 0,
            signal: SignalCondition::CommandCompleted { exit_code: Some(3) },
        },
        Duration::from_secs(1),
    )
    .unwrap();
    assert!(matches!(
        subscription.poll(&scheduler),
        Ok(Poll::Pending { .. })
    ));
    feed(
        &mut scheduler,
        id,
        b"\x1b]133;C\x07\x1b]133;D;3\x07\x1b]133;A\x07",
    );
    assert!(matches!(
        subscription.poll(&scheduler),
        Ok(Poll::Matched(_))
    ));
    assert!(matches!(
        subscription.poll(&scheduler),
        Ok(Poll::Pending { .. })
    ));
    feed(&mut scheduler, id, b"unrelated repaint");
    assert!(matches!(
        subscription.poll(&scheduler),
        Ok(Poll::Pending { .. })
    ));
    feed(&mut scheduler, id, b"\x1b]133;C\x07\x1b]133;D;3\x07");
    assert!(matches!(
        subscription.poll(&scheduler),
        Ok(Poll::Matched(_))
    ));
}

#[test]
fn lost_signal_history_is_not_a_timeout_or_a_silent_current_state_match() {
    use super::SignalCondition;
    let mut scheduler = Scheduler::default();
    let id = attached(&mut scheduler);
    for _ in 0..260 {
        feed(&mut scheduler, id, b"\x1b]133;A\x07");
    }
    let wait = Wait::new(
        &scheduler,
        id,
        Condition::SignalAfter {
            after_revision: 0,
            signal: SignalCondition::ShellPhase(crate::ShellPhase::PromptStart),
        },
        Duration::from_secs(1),
    )
    .unwrap();
    assert!(matches!(
        wait.poll(&scheduler),
        Err(Error::SignalGap {
            after_revision: 0,
            ..
        })
    ));
}

#[test]
fn conditional_actions_reject_stale_domains_before_calling_the_action() {
    use super::{RevisionGuard, conditional_action};
    let mut scheduler = Scheduler::default();
    let id = attached(&mut scheduler);
    let expected = RevisionGuard::capture(scheduler.session(id).unwrap());
    feed(&mut scheduler, id, b"new output");
    let mut called = false;
    let result = conditional_action(&mut scheduler, id, expected, |_| {
        called = true;
        Ok(())
    });
    assert!(matches!(result, Err(Error::StaleRevision { .. })));
    assert!(!called);
    let signal_only = RevisionGuard {
        signal: expected.signal,
        ..RevisionGuard::default()
    };
    conditional_action(&mut scheduler, id, signal_only, |_| {
        called = true;
        Ok(())
    })
    .unwrap();
    assert!(called);
}

#[test]
fn capture_distinguishes_wait_timeout_native_release_and_release_fail_safe() {
    use super::{Capture, CapturePoll, CaptureStatus, SynchronizationRelease};
    let mut scheduler = Scheduler::default();
    let id = attached(&mut scheduler);
    feed(&mut scheduler, id, b"\x1b[?2026hheld");
    let condition = Condition::Geometry {
        columns: 80,
        rows: 24,
    };
    let mut released =
        Capture::new(&scheduler, id, condition.clone(), Duration::from_secs(1)).unwrap();
    assert!(matches!(
        released.poll(&scheduler),
        Ok(CapturePoll::Pending { .. })
    ));
    feed(&mut scheduler, id, b"\x1b[?2026l");
    let CapturePoll::Complete(outcome) = released.poll(&scheduler).unwrap() else {
        panic!("native release did not complete capture")
    };
    assert_eq!(outcome.status, CaptureStatus::Matched);
    assert_eq!(outcome.evidence.release, SynchronizationRelease::Released);
    assert!(!outcome.observation.synchronization.active);

    feed(&mut scheduler, id, b"\x1b[?2026hheld again");
    let mut fail_safe = Capture::new(&scheduler, id, condition.clone(), Duration::from_secs(1))
        .unwrap()
        .with_synchronization_timeout(Duration::ZERO);
    let CapturePoll::Complete(outcome) = fail_safe.poll(&scheduler).unwrap() else {
        panic!("release fail-safe did not complete capture")
    };
    assert_eq!(outcome.status, CaptureStatus::Matched);
    assert_eq!(outcome.evidence.release, SynchronizationRelease::TimedOut);
    assert!(outcome.observation.synchronization.active);
    assert!(matches!(
        fail_safe.poll(&scheduler),
        Err(Error::AlreadyCompleted)
    ));

    let mut expired = Capture::new(&scheduler, id, condition, Duration::ZERO).unwrap();
    let CapturePoll::Complete(outcome) = expired.poll(&scheduler).unwrap() else {
        panic!("wait timeout did not produce evidence")
    };
    assert_eq!(outcome.status, CaptureStatus::TimedOut);
    assert_eq!(outcome.evidence.release, SynchronizationRelease::Pending);
    assert!(outcome.observation.visible_text.contains("held"));
}

#[test]
fn negation_needs_known_signals_and_fresh_text_evidence() {
    use super::SignalCondition;
    let mut scheduler = Scheduler::default();
    let id = attached(&mut scheduler);
    let missing = Wait::new(
        &scheduler,
        id,
        Condition::Not(Box::new(Condition::SignalState(
            SignalCondition::ProgramStatus {
                id: "tool".into(),
                state: crate::ProgramState::Working,
                kind: None,
                progress: None,
            },
        ))),
        Duration::from_secs(1),
    )
    .unwrap();
    assert!(matches!(missing.poll(&scheduler), Ok(Poll::Pending { .. })));
    feed(
        &mut scheduler,
        id,
        b"\x1b]7501;state=blocked:kind=permission:id=tool\x07",
    );
    matched(&missing, &scheduler);

    feed(&mut scheduler, id, b"error");
    let absent = Wait::after_input(
        &mut scheduler,
        id,
        Condition::Not(Box::new(Condition::VisibleText("error".into()))),
        Duration::from_secs(1),
        |session| session.send(b"go\r"),
    )
    .unwrap();
    assert!(matches!(absent.poll(&scheduler), Ok(Poll::Pending { .. })));
    feed(&mut scheduler, id, b"\r\nunrelated");
    assert!(matches!(absent.poll(&scheduler), Ok(Poll::Pending { .. })));
    feed(&mut scheduler, id, b"\x1b[2J\x1b[Hclean");
    matched(&absent, &scheduler);
}

#[test]
fn typed_signal_filters_observe_same_read_blocked_progress_and_context_exits() {
    use super::SignalCondition;
    let mut scheduler = Scheduler::default();
    let id = attached(&mut scheduler);
    let wait = Wait::new(
        &scheduler,
        id,
        Condition::All(vec![
            Condition::SignalAfter {
                after_revision: 0,
                signal: SignalCondition::ProgramStatus {
                    id: "tool".into(),
                    state: crate::ProgramState::Blocked,
                    kind: Some(crate::BlockedKind::Permission),
                    progress: Some(40),
                },
            },
            Condition::SignalAfter {
                after_revision: 0,
                signal: SignalCondition::Progress {
                    state: crate::ProgressSignalState::Set,
                    at_least: Some(60),
                },
            },
            Condition::SignalAfter {
                after_revision: 0,
                signal: SignalCondition::ContextExited {
                    id: Some("cmd".into()),
                    reason: Some(crate::ContextExitReason::Crash),
                },
            },
        ]),
        Duration::from_secs(1),
    )
    .unwrap();
    feed(&mut scheduler, id, b"\x1b]7501;state=blocked:kind=permission:progress=40:id=tool\x07\x1b]7501;state=working:id=tool\x07\x1b]9;4;1;70\x07\x1b]9;4;0\x07\x1b]3008;start=cmd;type=command\x07\x1b]3008;end=cmd;exit=crash\x07");
    matched(&wait, &scheduler);
    assert_eq!(
        scheduler
            .session(id)
            .unwrap()
            .activity_intelligence()
            .programs[0]
            .state,
        crate::ProgramState::Working
    );
}

#[test]
fn explicit_transition_conditions_exclude_reports_before_submitted_input() {
    use super::SignalCondition;
    let mut scheduler = Scheduler::default();
    let id = attached(&mut scheduler);
    feed(&mut scheduler, id, b"\x1b]133;D;0\x07");
    let wait = Wait::after_input(
        &mut scheduler,
        id,
        Condition::SignalAfter {
            after_revision: 0,
            signal: SignalCondition::CommandCompleted { exit_code: Some(0) },
        },
        Duration::from_secs(1),
        |session| session.send(b"go\r"),
    )
    .unwrap();
    assert!(matches!(wait.poll(&scheduler), Ok(Poll::Pending { .. })));
    feed(
        &mut scheduler,
        id,
        b"\x1b]133;C\x07\x1b]133;D;0\x07\x1b]133;A\x07",
    );
    matched(&wait, &scheduler);
}

#[test]
fn cancelled_capture_returns_current_diagnostics_without_claiming_a_match() {
    use super::{Capture, CapturePoll, CaptureStatus};
    let mut scheduler = Scheduler::default();
    let id = attached(&mut scheduler);
    feed(&mut scheduler, id, b"diagnostic evidence");
    let mut capture = Capture::new(
        &scheduler,
        id,
        Condition::VisibleText("never".into()),
        Duration::from_secs(1),
    )
    .unwrap();
    capture.cancellation_handle().cancel();
    let CapturePoll::Complete(outcome) = capture.poll(&scheduler).unwrap() else {
        panic!("cancelled capture did not complete")
    };
    assert_eq!(outcome.status, CaptureStatus::Cancelled);
    assert_eq!(outcome.evidence.condition_matched, None);
    assert!(
        outcome
            .observation
            .visible_text
            .contains("diagnostic evidence")
    );
}

#[cfg(all(feature = "pty", unix))]
#[test]
fn interactive_capture_reports_real_input_delivery_and_native_release() {
    use super::{Capture, CaptureStatus, SynchronizationRelease};
    let mut scheduler = Scheduler::default();
    let mut command = std::process::Command::new("/bin/sh");
    command.args(["-c", "printf 'ready\\n'; IFS= read -r answer; printf '\\033[?2026hresponse:%s\\033[?2026l' \"$answer\""]);
    let id = scheduler
        .spawn_command(SessionOptions::default(), command)
        .unwrap();
    Wait::new(
        &scheduler,
        id,
        Condition::VisibleText("ready".into()),
        Duration::from_secs(1),
    )
    .unwrap()
    .run(&mut scheduler, |_, _| Ok(()))
    .unwrap();
    let mut capture = Capture::after_input(
        &mut scheduler,
        id,
        Condition::VisibleText("response:hello".into()),
        Duration::from_secs(1),
        b"hello\n",
    )
    .unwrap();
    let outcome = capture.run(&mut scheduler, |_, _| Ok(())).unwrap();
    assert_eq!(outcome.status, CaptureStatus::Matched);
    assert_eq!(outcome.evidence.condition_matched, Some(true));
    assert_eq!(
        outcome.evidence.input_delivery.unwrap().state,
        crate::InputDeliveryState::Delivered
    );
    assert!(outcome.evidence.output_barrier_reached);
    assert_eq!(outcome.evidence.release, SynchronizationRelease::Released);
    assert!(!outcome.observation.synchronization.active);
    assert!(outcome.observation.visible_text.contains("response:hello"));
}

#[test]
fn composable_waits_do_not_spin_on_already_satisfied_idle_branches() {
    let mut scheduler = Scheduler::default();
    let id = attached(&mut scheduler);
    let wait = Wait::new(
        &scheduler,
        id,
        Condition::All(vec![
            Condition::Idle(Duration::ZERO),
            Condition::VisibleText("never".into()),
        ]),
        Duration::from_secs(1),
    )
    .unwrap();
    assert!(
        matches!(wait.poll(&scheduler), Ok(Poll::Pending { deadline }) if deadline == wait.deadline())
    );
}

#[test]
fn lost_raw_events_return_a_gap_instead_of_waiting_for_an_impossible_match() {
    let mut scheduler = Scheduler::default();
    let id = scheduler
        .insert(
            Session::replay(SessionOptions {
                event_retention: Some(0),
                ..SessionOptions::default()
            })
            .unwrap(),
        )
        .unwrap();
    feed(&mut scheduler, id, b"lost event");
    let wait = Wait::new(
        &scheduler,
        id,
        Condition::EventAfter {
            cursor: 0,
            kind: Some("output".into()),
        },
        Duration::from_secs(1),
    )
    .unwrap();
    assert!(matches!(
        wait.poll(&scheduler),
        Err(Error::EventGap { cursor: 0, .. })
    ));
}

#[test]
fn negated_prompt_can_match_a_fresh_native_transition_out_of_input() {
    let mut scheduler = Scheduler::default();
    let id = attached(&mut scheduler);
    feed(&mut scheduler, id, b"\x1b]133;A\x07> \x1b]133;B\x07");
    let wait = Wait::after_input(
        &mut scheduler,
        id,
        Condition::Not(Box::new(Condition::Prompt)),
        Duration::from_secs(1),
        |session| session.send(b"go\r"),
    )
    .unwrap();
    assert!(matches!(wait.poll(&scheduler), Ok(Poll::Pending { .. })));
    feed(&mut scheduler, id, b"\r\n\x1b]133;C\x07running");
    matched(&wait, &scheduler);
}

#[test]
fn current_after_input_predicates_never_match_replaced_permission_prompts() {
    use super::SignalCondition;
    let mut scheduler = Scheduler::default();
    let id = attached(&mut scheduler);
    let current = Wait::after_input(
        &mut scheduler,
        id,
        Condition::ProgramStatus {
            id: "tool".into(),
            state: crate::ProgramState::Blocked,
        },
        Duration::from_secs(1),
        |session| session.send(b"go\r"),
    )
    .unwrap();
    let detailed = Wait::after_input(
        &mut scheduler,
        id,
        Condition::SignalState(SignalCondition::ProgramStatus {
            id: "tool".into(),
            state: crate::ProgramState::Blocked,
            kind: Some(crate::BlockedKind::Permission),
            progress: None,
        }),
        Duration::from_secs(1),
        |session| session.send(b"go\r"),
    )
    .unwrap();
    let transition = Wait::new(
        &scheduler,
        id,
        Condition::SignalAfter {
            after_revision: 0,
            signal: SignalCondition::ProgramStatus {
                id: "tool".into(),
                state: crate::ProgramState::Blocked,
                kind: Some(crate::BlockedKind::Permission),
                progress: None,
            },
        },
        Duration::from_secs(1),
    )
    .unwrap();
    feed(
        &mut scheduler,
        id,
        b"\x1b]7501;state=blocked:kind=permission:id=tool\x07\x1b]7501;state=idle:id=tool\x07",
    );
    assert!(matches!(current.poll(&scheduler), Ok(Poll::Pending { .. })));
    assert!(matches!(
        detailed.poll(&scheduler),
        Ok(Poll::Pending { .. })
    ));
    matched(&transition, &scheduler);
    feed(
        &mut scheduler,
        id,
        b"\x1b]7501;state=blocked:kind=permission:id=tool\x07",
    );
    matched(&current, &scheduler);
    matched(&detailed, &scheduler);
}

#[test]
fn shell_and_context_current_waits_exclude_same_read_replaced_states() {
    use super::SignalCondition;
    let mut scheduler = Scheduler::default();
    let id = attached(&mut scheduler);
    let shell = Wait::after_input(
        &mut scheduler,
        id,
        Condition::ShellPhase(crate::ShellPhase::CommandEnd),
        Duration::from_secs(1),
        |session| session.send(b"go\r"),
    )
    .unwrap();
    let context = Wait::after_input(
        &mut scheduler,
        id,
        Condition::Context {
            id: Some("remote".into()),
            kind: Some(crate::ExecutionContextKind::Remote),
        },
        Duration::from_secs(1),
        |session| session.send(b"go\r"),
    )
    .unwrap();
    let historical = Wait::new(
        &scheduler,
        id,
        Condition::All(vec![
            Condition::SignalAfter {
                after_revision: 0,
                signal: SignalCondition::ShellPhase(crate::ShellPhase::CommandEnd),
            },
            Condition::SignalAfter {
                after_revision: 0,
                signal: SignalCondition::Context {
                    id: Some("remote".into()),
                    kind: Some(crate::ExecutionContextKind::Remote),
                },
            },
        ]),
        Duration::from_secs(1),
    )
    .unwrap();
    feed(&mut scheduler, id, b"\x1b]133;D;0\x07\x1b]133;A\x07\x1b]3008;start=remote;type=remote\x07\x1b]3008;end=remote\x07");
    assert!(matches!(shell.poll(&scheduler), Ok(Poll::Pending { .. })));
    assert!(matches!(context.poll(&scheduler), Ok(Poll::Pending { .. })));
    matched(&historical, &scheduler);
    feed(
        &mut scheduler,
        id,
        b"\x1b]133;D;0\x07\x1b]3008;start=remote;type=remote\x07",
    );
    matched(&shell, &scheduler);
    matched(&context, &scheduler);
}

#[test]
fn repeated_reports_prove_current_state_freshness_after_input() {
    use super::SignalCondition;
    let mut scheduler = Scheduler::default();
    let id = attached(&mut scheduler);
    let reports = b"\x1b]7501;state=blocked:kind=permission:id=tool\x07\x1b]9;4;1;70\x07";
    feed(&mut scheduler, id, reports);
    let wait = Wait::after_input(
        &mut scheduler,
        id,
        Condition::All(vec![
            Condition::ProgramStatus {
                id: "tool".into(),
                state: crate::ProgramState::Blocked,
            },
            Condition::SignalState(SignalCondition::Progress {
                state: crate::ProgressSignalState::Set,
                at_least: Some(60),
            }),
        ]),
        Duration::from_secs(1),
        |session| session.send(b"go\r"),
    )
    .unwrap();
    assert!(matches!(wait.poll(&scheduler), Ok(Poll::Pending { .. })));
    feed(&mut scheduler, id, reports);
    matched(&wait, &scheduler);
}

#[cfg(all(feature = "pty", unix))]
pub(super) fn queued_report_session() -> (Scheduler, SessionId) {
    use std::{
        sync::{Arc, mpsc},
        time::Instant,
    };
    let mut command = std::process::Command::new("/bin/sh");
    command.args([
        "-c",
        "printf '\\033]133;D;0\\007ready'; while IFS= read -r line; do printf '\\033]133;D;0\\007'; done",
    ]);
    let mut session = Session::spawn_command(SessionOptions::default(), command).unwrap();
    let (sender, receiver) = mpsc::channel();
    session.set_waker(Arc::new(move || {
        let _ = sender.send(());
    }));
    let deadline = Instant::now() + Duration::from_secs(1);
    while session.capture_output_barrier().received_bytes < b"\x1b]133;D;0\x07ready".len() as u64 {
        receiver
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap();
    }
    let barrier = session.capture_output_barrier();
    assert!(!session.output_barrier_reached(barrier).unwrap());
    let mut scheduler = Scheduler::default();
    let id = scheduler.insert(session).unwrap();
    (scheduler, id)
}

#[cfg(all(feature = "pty", unix))]
#[test]
fn unapplied_reports_reject_synchronous_input_and_guarded_actions_without_sending() {
    use super::{Capture, RevisionGuard, conditional_action};
    let (mut scheduler, id) = queued_report_session();
    let guard = RevisionGuard::capture(scheduler.session(id).unwrap());
    let mut called = false;
    assert!(matches!(
        Wait::after_input(
            &mut scheduler,
            id,
            Condition::VisibleText("ready".into()),
            Duration::from_secs(1),
            |session| {
                called = true;
                session.send(b"never\n")
            },
        ),
        Err(Error::PendingOutput)
    ));
    assert!(!called);
    assert!(matches!(
        Capture::after_input(
            &mut scheduler,
            id,
            Condition::CommandCompleted {
                after_revision: 0,
                exit_code: Some(0),
            },
            Duration::from_secs(1),
            b"never\n",
        ),
        Err(Error::PendingOutput)
    ));
    assert_eq!(
        RevisionGuard::capture(scheduler.session(id).unwrap()),
        guard
    );
    assert!(matches!(
        conditional_action(&mut scheduler, id, guard, |session| {
            called = true;
            session.send(b"never\n")
        }),
        Err(Error::PendingOutput)
    ));
    assert!(!called);
    assert_eq!(
        scheduler
            .session(id)
            .unwrap()
            .transport_diagnostics()
            .unwrap()
            .accepted_input_bytes,
        0
    );
}

#[cfg(all(feature = "pty", unix))]
#[test]
fn sequence_applies_queued_reports_before_input_and_requires_a_new_report() {
    use super::Sequence;
    let (mut scheduler, id) = queued_report_session();
    let mut sequence = Sequence::new(&scheduler, id, Duration::from_secs(1))
        .unwrap()
        .send(b"go\n".to_vec())
        .expect(Condition::CommandCompleted {
            after_revision: 0,
            exit_code: Some(0),
        });
    let deadline = sequence.deadline();
    assert!(matches!(
        sequence.poll(&mut scheduler),
        Ok(Poll::Pending { deadline: due }) if due == deadline
    ));
    assert_eq!(
        scheduler
            .session(id)
            .unwrap()
            .transport_diagnostics()
            .unwrap()
            .accepted_input_bytes,
        0
    );
    let updates = scheduler.service();
    assert!(matches!(
        sequence.poll_updates(&mut scheduler, &updates),
        Ok(Poll::Pending { .. })
    ));
    assert!(matches!(
        sequence.poll(&mut scheduler),
        Ok(Poll::Pending { .. })
    ));
    assert_eq!(
        scheduler
            .session(id)
            .unwrap()
            .transport_diagnostics()
            .unwrap()
            .accepted_input_bytes,
        3
    );
    sequence.run(&mut scheduler, |_, _| Ok(())).unwrap();
    assert_eq!(sequence.deadline(), deadline);
    assert_eq!(
        scheduler
            .session(id)
            .unwrap()
            .transport_diagnostics()
            .unwrap()
            .accepted_input_bytes,
        3
    );
}

mod semantic;
