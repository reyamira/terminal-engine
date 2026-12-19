use super::*;
use std::time::Duration;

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
        let mut writes = VecDeque::from([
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
    let mut writes = VecDeque::from([PendingWrite {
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
