//! Inspect scrollback without moving the primary viewport, then restore a screen.
use terminal_engine::{ScrollNavigation, Session, SessionOptions};

fn main() -> terminal_engine::Result<()> {
    let options = {
        let mut options: SessionOptions = Default::default();
        options.rows = 2;
        options.event_retention = Some(32);
        options
    };
    let mut session = Session::replay(options.clone())?;
    session.feed(b"first\r\nsecond\r\nthird\x1b]133;D;7\x07")?;
    let mut view = session.view()?;
    view.scroll(ScrollNavigation::Top)?;
    session.feed(b"\r\nfourth")?;
    println!("observer:\n{}", view.read("viewport", "plain")?);
    println!("primary:\n{}", session.read("viewport", "plain")?);
    assert_eq!(session.info().viewport_offset, 0);
    assert!(view.viewport_offset()? > 0);
    assert_eq!(
        session.intelligence().last_command.unwrap().exit_code,
        Some(7)
    );
    let restored = Session::restore(&session.snapshot()?, options)?;
    assert_eq!(
        session.read("screen", "plain")?,
        restored.read("screen", "plain")?
    );
    assert!(restored.intelligence().last_command.is_none());
    assert_ne!(restored.id(), session.id());
    Ok(())
}
