use super::*;
use std::time::Duration;

fn pending_writes(writes: impl IntoIterator<Item = PendingWrite>) -> PendingWrites {
    let mut pending = PendingWrites::default();
    for write in writes {
        pending.push_back(write);
    }
    pending
}

#[tokio::test]
async fn scrollback_is_private_and_stale_paste_is_rejected() -> Result<()> {
    let session = Session::spawn(
        vec![
            "/bin/sh".into(),
            "-c".into(),
            r"printf '\033[?2004hFIRST\nsecond\nthird\nfourth\nLAST'; exec cat".into(),
        ],
        32,
        3,
    )?;
    let mut updates = session.subscribe();
    session.create_view(1).await?;
    session.create_view(2).await?;
    tokio::time::timeout(Duration::from_secs(3), async {
        while !session.snapshot_view(1).await?.ansi.contains("LAST") {
            updates.changed().await?;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    session.scroll_view(1, 10).await?;
    let history = session.snapshot_view(1).await?;
    let live = session.snapshot_view(2).await?;
    assert!(history.ansi.contains("FIRST"));
    assert!(live.ansi.contains("LAST") && !live.ansi.contains("FIRST"));
    assert!(live.bracketed_paste);
    let stale = BrowserInput::Paste {
        text: "do not send\n".into(),
        reviewed_bracketed: false,
    };
    let delivery = session.queue_input(stale, Arc::new(AtomicBool::new(true)))?;
    assert_eq!(delivery.await??, InputOutcome::Rejected);
    session.shutdown();
    Ok(())
}

#[test]
fn revoked_input_never_retries_or_replays_and_other_writes_keep_order() -> Result<()> {
    struct Writer {
        bytes: Vec<u8>,
        first: Option<io::Result<usize>>,
        revoke: Option<Arc<AtomicBool>>,
        calls: usize,
    }
    impl Write for Writer {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.calls += 1;
            let result = self.first.take().unwrap_or(Ok(bytes.len()));
            if let Ok(count) = &result {
                self.bytes.extend_from_slice(&bytes[..*count]);
            }
            if let Some(lease) = self.revoke.take() {
                lease.store(false, Ordering::Release);
            }
            result
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    for (first, outcome, expected) in [
        (Ok(1), InputOutcome::Interrupted, b"oreplynew".as_slice()),
        (
            Err(io::ErrorKind::Interrupted.into()),
            InputOutcome::Rejected,
            b"replynew".as_slice(),
        ),
        (
            Err(io::ErrorKind::WouldBlock.into()),
            InputOutcome::Rejected,
            b"replynew".as_slice(),
        ),
    ] {
        let lease = Arc::new(AtomicBool::new(true));
        let (old_reply, mut old_result) = oneshot::channel();
        let (new_reply, mut new_result) = oneshot::channel();
        let mut writes = pending_writes([
            PendingWrite {
                bytes: b"old".to_vec(),
                offset: 0,
                authorized: Some(lease.clone()),
                reply: Some(old_reply),
            },
            PendingWrite {
                bytes: b"reply".to_vec(),
                offset: 0,
                authorized: None,
                reply: None,
            },
            PendingWrite {
                bytes: b"new".to_vec(),
                offset: 0,
                authorized: Some(Arc::new(AtomicBool::new(true))),
                reply: Some(new_reply),
            },
        ]);
        let mut writer = Writer {
            bytes: Vec::new(),
            first: Some(first),
            revoke: Some(lease),
            calls: 0,
        };
        pty::write_pending(&mut writes, &mut writer)?;
        pty::write_pending(&mut writes, &mut writer)?;
        assert_eq!(old_result.try_recv()??, outcome);
        assert_eq!(new_result.try_recv()??, InputOutcome::Written);
        assert_eq!(writer.bytes, expected);
        assert_eq!(writer.calls, 3);
        pty::write_pending(&mut writes, &mut writer)?;
        assert_eq!(writer.calls, 3);
    }
    Ok(())
}

#[test]
fn revoked_queued_input_is_rejected_without_a_write() -> Result<()> {
    let (reply, mut result) = oneshot::channel();
    let mut writes = pending_writes([PendingWrite {
        bytes: b"never".to_vec(),
        offset: 0,
        authorized: Some(Arc::new(AtomicBool::new(false))),
        reply: Some(reply),
    }]);
    let mut bytes = Vec::new();
    pty::write_pending(&mut writes, &mut bytes)?;
    assert!(bytes.is_empty());
    assert_eq!(result.try_recv()??, InputOutcome::Rejected);
    Ok(())
}

#[tokio::test]
async fn encoded_input_limit_rejects_expansion_without_blocking_later_input() -> Result<()> {
    let limits = crate::Limits {
        max_input_bytes: 1,
        ..Default::default()
    };
    let session = Session::spawn_with_limits(vec!["/bin/cat".into()], 32, 3, limits)?;
    let oversized = BrowserInput::Key {
        code: "ArrowUp".into(),
        key: "ArrowUp".into(),
        action: terminal_engine::KeyAction::Press,
        modifiers: 0,
        consumed_modifiers: 0,
        text: String::new(),
    };
    let rejected = session.queue_input(oversized, Arc::new(AtomicBool::new(true)))?;
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(3), rejected).await???,
        InputOutcome::Rejected
    );
    let written = session.queue_input(
        BrowserInput::Text { text: "x".into() },
        Arc::new(AtomicBool::new(true)),
    )?;
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(3), written).await???,
        InputOutcome::Written
    );
    session.shutdown();
    Ok(())
}

fn idle_driver(limits: crate::Limits) -> Result<(Session, Driver)> {
    let wake = NativePtyWake::new()?;
    let (commands, receiver) = mpsc::sync_channel(COMMAND_CAPACITY);
    let (updates, _) = watch::channel(0);
    let stopped = Arc::new(AtomicBool::new(false));
    let removed_views = Arc::new(Mutex::new(HashSet::new()));
    let driver = Driver::new(
        vec!["/bin/cat".into()],
        32,
        3,
        limits,
        ActorContext {
            receiver,
            removed_views: removed_views.clone(),
            wake: wake.clone(),
            stopped: stopped.clone(),
            updates: updates.clone(),
        },
    )?;
    let session = Session {
        shared: Arc::new(Shared {
            commands,
            removed_views,
            wake,
            stopped,
            owner: Mutex::new(None),
            updates,
            limits,
        }),
    };
    Ok((session, driver))
}

#[test]
fn terminal_replies_have_separate_capacity_and_backpressure_every_read() -> Result<()> {
    struct Queries {
        remaining: usize,
        reads: usize,
    }
    impl Read for Queries {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            self.reads += 1;
            if self.remaining == 0 {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            self.remaining -= 1;
            buffer[..4].copy_from_slice(b"\x1b[5n");
            Ok(4)
        }
    }
    struct Blocked;
    impl Write for Blocked {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::ErrorKind::WouldBlock.into())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let limits = crate::Limits {
        max_pending_inputs: 1,
        ..Default::default()
    };
    let (session, mut driver) = idle_driver(limits)?;
    let mut buffer = [0; 32];
    let mut queries = Queries {
        remaining: 1,
        reads: 0,
    };
    driver.read_output(&mut queries, &mut buffer)?;
    let (reply, mut result) = oneshot::channel();
    driver.command(Command::Input(
        BrowserInput::Text { text: "x".into() },
        Arc::new(AtomicBool::new(true)),
        reply,
    ))?;
    assert_eq!(driver.writes.inputs, 1);

    // Saturating browser input must not consume any of the terminal reply slots.
    queries.remaining = REPLY_CAPACITY;
    queries.reads = 0;
    driver.read_output(&mut queries, &mut buffer)?;
    assert_eq!(queries.reads, REPLY_CAPACITY - 1);
    assert_eq!(queries.remaining, 1);
    assert_eq!(driver.writes.replies, REPLY_CAPACITY);
    assert!(!driver.can_read_output());
    pty::write_pending(&mut driver.writes, &mut Blocked)?;
    driver.read_output(&mut queries, &mut buffer)?;
    assert_eq!(queries.reads, REPLY_CAPACITY - 1);

    // A resize can also emit a reply and must wait, without losing the command.
    let (resize_reply, mut resized) = oneshot::channel();
    session.send(Command::Resize(33, 3, resize_reply))?;
    assert!(!driver.dispatch_commands()?);
    assert!(matches!(
        resized.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));

    let mut written = Vec::new();
    pty::write_pending(&mut driver.writes, &mut written)?;
    assert_eq!(result.try_recv()??, InputOutcome::Written);
    let mut expected = b"\x1b[0nx".to_vec();
    expected.extend(b"\x1b[0n".repeat(REPLY_CAPACITY - 1));
    assert_eq!(written, expected);
    assert!(driver.can_read_output());
    assert!(driver.dispatch_commands()?);
    resized.try_recv()??;

    driver.read_output(&mut queries, &mut buffer)?;
    assert_eq!(queries.remaining, 0);
    pty::write_pending(&mut driver.writes, &mut written)?;
    expected.extend_from_slice(b"\x1b[0n");
    assert_eq!(written, expected);
    assert!(!driver.closed);
    Ok(())
}

#[test]
fn disconnect_cleanup_survives_a_saturated_command_channel() -> Result<()> {
    let limits = crate::Limits {
        max_peers: 1,
        ..Default::default()
    };
    let (session, mut driver) = idle_driver(limits)?;
    let (reply, mut attached) = oneshot::channel();
    driver.command(Command::CreateView(1, reply))?;
    attached.try_recv()??;
    for _ in 0..COMMAND_CAPACITY {
        let (reply, _) = oneshot::channel();
        session.send(Command::ScrollView(u64::MAX, 0, reply))?;
    }
    let (reply, _) = oneshot::channel();
    assert!(session.send(Command::CreateView(2, reply)).is_err());
    session.remove_view(1);
    session.remove_view(1);
    driver.dispatch_commands()?;

    // The observer resource must be reusable, not merely absent from a cleanup queue.
    let (reply, mut attached) = oneshot::channel();
    driver.command(Command::CreateView(2, reply))?;
    attached.try_recv()??;
    assert!(!driver.views.contains_key(&1));
    assert!(driver.views.contains_key(&2));
    Ok(())
}

#[test]
fn disconnected_attachment_is_not_created_after_cleanup() -> Result<()> {
    let (session, mut driver) = idle_driver(crate::Limits::default())?;
    let (reply, attached) = oneshot::channel();
    session.send(Command::CreateView(1, reply))?;
    drop(attached);
    session.remove_view(1);
    driver.dispatch_commands()?;
    assert!(!driver.views.contains_key(&1));
    Ok(())
}
