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
