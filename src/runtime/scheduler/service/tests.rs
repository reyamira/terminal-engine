use super::*;
use crate::SessionOptions;

#[test]
fn host_mutations_remain_visible_in_updates() {
    let mut session = Session::replay(SessionOptions::default()).unwrap();
    session.feed(b"\x1b[?25l").unwrap();
    let mut service = SessionService::default();
    assert!(service.service([&mut session])[0].changed);
    assert!(!service.service([&mut session])[0].changed);
    session.feed(b"host-marker").unwrap();
    let updates = service.service([&mut session]);
    assert!(updates[0].changed);
    assert_eq!(updates[0].revision, session.revision());
}

#[cfg(feature = "pty")]
fn finished_session(marker: &str) -> Session {
    let mut command = std::process::Command::new("/bin/sh");
    command.args(["-c", "printf '\x1b[?25l%s' \"$1\"; exit 7", "test", marker]);
    let mut session = Session::spawn_command(SessionOptions::default(), command).unwrap();
    let (sender, receiver) = std::sync::mpsc::channel();
    session.set_waker(Arc::new(move || {
        let _ = sender.send(());
    }));
    let limit = Instant::now() + Duration::from_secs(2);
    while session.is_alive() || session.pending_output_bytes() < b"\x1b[?25l".len() + marker.len() {
        receiver
            .recv_timeout(limit.saturating_duration_since(Instant::now()))
            .unwrap();
    }
    assert!(session.pending_output_bytes() > 0);
    session
}

#[cfg(feature = "pty")]
#[test]
fn host_interrupt_finishes_healthy_sessions_and_rearms_backlog() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let mut first = finished_session("first");
    let mut second = finished_session("second");
    let wakes = Arc::new(AtomicUsize::new(0));
    let notify = wakes.clone();
    let mut service = SessionService::default();
    service.set_waker(Arc::new(move || {
        notify.fetch_add(1, Ordering::Relaxed);
    }));
    let mut checks = 0;
    let mut before_rearm = 0;
    let updates =
        service.service_while([&mut first, &mut second], ServiceBudget::default(), || {
            checks += 1;
            if checks == 2 {
                before_rearm = wakes.load(Ordering::Relaxed);
                true
            } else {
                false
            }
        });
    assert!(updates[0].bytes_consumed > 0);
    assert_eq!(updates[1].bytes_consumed, 0);
    assert!(
        updates
            .iter()
            .all(|update| !update.alive && update.error.is_none())
    );
    assert_eq!(first.info().exit_code, Some(7));
    assert_eq!(second.info().exit_code, Some(7));
    assert!(wakes.load(Ordering::Relaxed) > before_rearm);
    let updates = service.service([&mut first, &mut second]);
    assert!(updates.iter().all(|update| update.error.is_none()));
    assert_eq!(first.pending_output_bytes(), 0);
    assert_eq!(second.pending_output_bytes(), 0);
}

#[cfg(feature = "pty")]
#[test]
fn scheduler_global_byte_budget_rotates_between_owner_turns() {
    let mut scheduler = Scheduler::default();
    let first = scheduler.insert(finished_session("first")).unwrap();
    let second = scheduler.insert(finished_session("second")).unwrap();
    let budget = ServiceBudget {
        bytes: Some(1),
        deadline: None,
    };
    let updates = scheduler.service_while(budget, || false);
    assert!(
        updates
            .iter()
            .find(|update| update.id == first)
            .unwrap()
            .bytes_consumed
            > 0
    );
    assert_eq!(
        updates
            .iter()
            .find(|update| update.id == second)
            .unwrap()
            .bytes_consumed,
        0
    );
    // The unserved session must go first, although the first buffer exceeded one byte.
    let updates = scheduler.service_while(budget, || false);
    assert_eq!(updates[0].id, second);
    assert_eq!(scheduler.session(second).unwrap().pending_output_bytes(), 0);
    assert!(updates[0].bytes_consumed > 0);
}

#[cfg(feature = "pty")]
#[test]
fn expired_deadline_and_zero_bytes_still_finish_exit() {
    let mut session = finished_session("pending");
    let pending = session.pending_output_bytes();
    let mut service = SessionService::default();
    let updates = service.service_until([&mut session], Some(Instant::now()));
    assert_eq!(updates[0].bytes_consumed, 0);
    assert!(!updates[0].alive);
    assert!(!updates[0].output_drained);
    assert_eq!(session.info().exit_code, Some(7));
    let updates = service.service_while(
        [&mut session],
        ServiceBudget {
            bytes: Some(0),
            deadline: None,
        },
        || false,
    );
    assert_eq!(updates[0].bytes_consumed, 0);
    assert_eq!(session.pending_output_bytes(), pending);
    service.service([&mut session]);
    assert_eq!(session.pending_output_bytes(), 0);
}

#[cfg(feature = "pty")]
#[test]
fn expired_internal_slices_make_round_robin_progress() {
    let mut scheduler = Scheduler::new(SchedulerConfig {
        time_per_session: Duration::ZERO,
        ..Default::default()
    });
    scheduler.set_service_time_budget(Duration::ZERO);
    let ids: Vec<_> = ["first", "second", "third"]
        .into_iter()
        .map(|marker| scheduler.insert(finished_session(marker)).unwrap())
        .collect();
    let stopped = scheduler.service_while(ServiceBudget::default(), || true);
    assert!(stopped.iter().all(|update| update.bytes_consumed == 0));
    let mut ids = ids;
    ids.rotate_left(1);
    for (turn, &id) in ids.iter().enumerate() {
        let updates = scheduler.service();
        let mut parsed = updates.iter().filter(|update| update.bytes_consumed > 0);
        assert_eq!(parsed.next().unwrap().id, id);
        assert!(parsed.next().is_none());
        assert_eq!(scheduler.session(id).unwrap().info().exit_code, Some(7));
        assert_eq!(scheduler.service_statistics().turns, (turn + 2) as u64);
    }
    assert!(scheduler.service_statistics().maximum_ready_wait_turns >= 2);
    for _ in 0..ids.len() {
        scheduler.service();
    }
    assert!(
        ids.iter()
            .all(|id| scheduler.session(*id).unwrap().pending_output_bytes() == 0)
    );
}

#[test]
fn short_host_slices_stop_waking_after_idle_traversal() {
    let mut a = Session::replay(SessionOptions::default()).unwrap();
    let mut b = Session::replay(SessionOptions::default()).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let mut host = SessionService::default();
    host.set_service_time_budget(Duration::ZERO);
    host.set_waker(Arc::new(move || tx.send(()).unwrap()));
    host.service([&mut a, &mut b]);
    rx.try_recv().unwrap();
    host.service([&mut a, &mut b]);
    assert!(rx.try_recv().is_err());
}

#[cfg(feature = "pty")]
#[test]
fn host_expired_budget_rotates_finish_work_and_rearms_deferred_sessions() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let mut first = finished_session("first");
    let mut second = finished_session("second");
    let wakes = Arc::new(AtomicUsize::new(0));
    let notify = wakes.clone();
    let mut service = SessionService::default();
    service.set_waker(Arc::new(move || {
        notify.fetch_add(1, Ordering::Relaxed);
    }));
    let expired = Some(Instant::now());
    for _ in 0..2 {
        let updates = service.service_until([&mut first, &mut second], expired);
        assert!(updates.iter().all(|update| update.bytes_consumed == 0));
    }
    assert_eq!(first.info().exit_code, Some(7));
    assert_eq!(second.info().exit_code, Some(7));
    assert!(wakes.load(Ordering::Relaxed) >= 2);
    assert!(first.pending_output_bytes() > 0 && second.pending_output_bytes() > 0);
}

#[cfg(feature = "pty")]
#[test]
fn byte_limited_backlog_makes_round_robin_progress_until_drained() {
    let mut scheduler = Scheduler::default();
    scheduler.set_service_time_budget(Duration::from_secs(1));
    let marker = "x".repeat(96_000);
    let ids: Vec<_> = (0..3)
        .map(|_| {
            let mut command = std::process::Command::new("/bin/sh");
            command.args([
                "-c",
                "printf '\\033[?25l%s' \"$1\"; exit 7",
                "test",
                &marker,
            ]);
            let mut session = Session::spawn_command(SessionOptions::default(), command).unwrap();
            let (sender, receiver) = std::sync::mpsc::channel();
            session.set_waker(Arc::new(move || {
                let _ = sender.send(());
            }));
            let limit = Instant::now() + Duration::from_secs(2);
            while session.pending_output_bytes() == 0 {
                receiver
                    .recv_timeout(limit.saturating_duration_since(Instant::now()))
                    .unwrap();
            }
            scheduler.insert(session).unwrap()
        })
        .collect();
    let mut progress = [0usize; 3];
    let budget = ServiceBudget {
        bytes: Some(1),
        deadline: None,
    };
    for turn in 0..64 {
        let updates = scheduler.service_while(budget, || false);
        if updates.is_empty() {
            assert!(scheduler.wait(Some(Duration::from_secs(2))));
            continue;
        }
        for update in updates {
            assert!(update.error.is_none());
            let index = ids.iter().position(|id| *id == update.id).unwrap();
            progress[index] += update.bytes_consumed;
        }
        if turn == 2 {
            assert!(progress.iter().all(|bytes| *bytes > 0));
        }
        if ids
            .iter()
            .all(|id| scheduler.session(*id).unwrap().output_drained())
        {
            break;
        }
    }
    assert_eq!(progress, [marker.len() + b"\x1b[?25l".len(); 3]);
    assert!(scheduler.service_statistics().byte_budget_yields > 0);
}

#[cfg(feature = "pty")]
#[test]
fn contended_bulk_yields_to_interactive_output_between_buffers() {
    let mut first = finished_session(&"x".repeat(32_000));
    let mut second = finished_session(&"y".repeat(32_000));
    let mut probe = finished_session("probe");
    let mut service = SessionService::default();
    service.set_service_time_budget(Duration::from_secs(1));
    let updates = service.service([&mut first, &mut second, &mut probe]);
    assert!(updates[0].bytes_consumed > 0);
    assert_eq!(updates[1].bytes_consumed, 0);
    assert!(probe.output_drained());
    let mut probe = finished_session("another probe");
    let updates = service.service([&mut first, &mut second, &mut probe]);
    assert_eq!(updates[0].bytes_consumed, 0);
    assert!(updates[1].bytes_consumed > 0);
    assert!(probe.output_drained());
    while first.pending_output_bytes() != 0 || second.pending_output_bytes() != 0 {
        service.service([&mut first, &mut second]);
    }
    assert!(first.output_drained() && second.output_drained());
}
