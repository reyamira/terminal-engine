use super::*;

#[cfg(feature = "pty")]
#[test]
fn final_output_survives_exit_and_bounded_service() {
    let mut scheduler = Scheduler::new(SchedulerConfig {
        bytes_per_session: NonZeroUsize::new(1).unwrap(),
        ..SchedulerConfig::default()
    });
    let mut command = Command::new("/bin/sh");
    // The PTY translates each LF into CRLF. Drain more than two full
    // buffers and check both the full history and the final partial line.
    command.args(["-c", "printf '\\033[?25l'; i=0; while [ \"$i\" -lt 30000 ]; do printf 'line\\n'; i=$((i+1)); done; printf final-marker; exit 7"]);
    let id = scheduler
        .spawn_command(SessionOptions::default(), command)
        .unwrap();
    let limit = Instant::now() + Duration::from_secs(5);
    let mut total = 0;
    let mut turns = 0;
    loop {
        assert!(scheduler.wait(Some(limit.saturating_duration_since(Instant::now()))));
        let updates = scheduler.service();
        assert!(updates.iter().all(|update| update.error.is_none()));
        for update in &updates {
            total += update.bytes_consumed;
            turns += usize::from(update.bytes_consumed > 0);
        }
        if updates
            .iter()
            .any(|update| update.id == id && !update.alive && update.output_drained)
        {
            break;
        }
        assert!(Instant::now() < limit, "process did not finish");
    }
    assert_eq!(
        total,
        b"\x1b[?25l".len() + 30_000 * b"line\r\n".len() + b"final-marker".len()
    );
    assert!(turns >= 3);
    let session = scheduler.session(id).unwrap();
    assert_eq!(session.info().exit_code, Some(7));
    assert!(session.info().scrollback_rows > 29_900);
    assert!(
        session
            .read("screen", "plain")
            .unwrap()
            .contains("final-marker")
    );
}

#[test]
fn host_wakes_coalesce_and_rearm() {
    let mut scheduler = Scheduler::default();
    let wake = scheduler.wake_handle();
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                for _ in 0..1000 {
                    assert!(wake.wake());
                }
            })
            .join()
            .unwrap();
    });
    let mut session = Session::replay(SessionOptions::default()).unwrap();
    session.feed(b"\x1b[?25l").unwrap();
    let id = scheduler.insert(session).unwrap();
    assert!(scheduler.wait(Some(Duration::ZERO)));
    scheduler.service();
    scheduler.remove(id).unwrap();
    assert!(!scheduler.wait(Some(Duration::ZERO)));
    let worker = std::thread::spawn(move || wake.wake());
    assert!(scheduler.wait(Some(Duration::from_secs(1))));
    assert!(worker.join().unwrap());
    let wake = scheduler.wake_handle();
    drop(scheduler);
    assert!(!wake.wake());
}

#[test]
fn host_mutation_is_serviced_after_unwind() {
    let mut scheduler = Scheduler::default();
    let id = scheduler
        .insert(Session::replay(SessionOptions::default()).unwrap())
        .unwrap();
    scheduler.service();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        scheduler.with_session(id, |session| {
            #[cfg(feature = "pty")]
            session.set_waker(Arc::new(|| {}));
            session.feed(b"\x1b[?25lhost-marker").unwrap();
            panic!("host callback failed");
        });
    }));
    assert!(result.is_err());
    assert!(scheduler.wait(Some(Duration::ZERO)));
    let updates = scheduler.service();
    assert!(updates[0].changed);
    assert!(updates[0].error.is_none());
    assert!(
        scheduler
            .session(id)
            .unwrap()
            .read("screen", "plain")
            .unwrap()
            .contains("host-marker")
    );
    assert!(!scheduler.wait(Some(Duration::ZERO)));
}

#[test]
fn replacement_reindexes_and_ignores_old_wakes() {
    let mut scheduler = Scheduler::default();
    let old = scheduler
        .insert(Session::replay(SessionOptions::default()).unwrap())
        .unwrap();
    scheduler.service();
    #[cfg(feature = "pty")]
    let stale = scheduler.sessions[&old].wake.clone();
    let replacement = Session::replay(SessionOptions::default()).unwrap();
    let new = replacement.id();
    let (current, removed) = scheduler
        .with_session(old, |session| std::mem::replace(session, replacement))
        .unwrap();
    assert_eq!(current, new);
    assert_eq!(removed.id(), old);
    assert!(scheduler.session(old).is_none());
    assert!(scheduler.session(new).is_some());
    // Model an already-published callback racing with replacement/removal.
    #[cfg(feature = "pty")]
    scheduler
        .host
        .sender
        .send(Wake::Session(old, stale.token.clone()))
        .unwrap();
    let updates = scheduler.service();
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].id, new);
    scheduler.remove(new).unwrap();
    #[cfg(feature = "pty")]
    scheduler
        .host
        .sender
        .send(Wake::Session(new, Arc::new(())))
        .unwrap();
    assert!(!scheduler.wait(Some(Duration::ZERO)));
}
