use crate::{CommandId, PromptId, Result, Session, SessionOptions};

#[test]
fn output_follows_scrollback_without_capturing_commands_or_prompts() -> Result<()> {
    let mut session = Session::replay(SessionOptions {
        rows: 3,
        columns: 24,
        event_retention: Some(0),
        ..Default::default()
    })?;
    session.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07secret\r\n\x1b]133;C\x07first\r\nsecond\r\n\x1b]133;D;2\x07")?;
    let first = session.command_history().last_failure().unwrap().id;
    session.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07next\r\n\x1b]133;C\x07third\x1b]133;D;0\x07$ ")?;
    assert_eq!(
        session.command_output(first)?.as_deref(),
        Some("first\nsecond")
    );
    assert_eq!(session.last_command_output()?.as_deref(), Some("third"));
    assert!(session.selection_text()?.is_empty());
    assert_eq!(session.info().viewport_offset, 0);
    session.feed(b"\x1bc")?;
    assert_eq!(session.command_output(first)?, None);
    assert_eq!(session.last_command(), None);
    Ok(())
}

#[test]
fn output_start_excludes_the_cell_before_a_pending_wrap() -> Result<()> {
    for output in ["", "x", "12345678", "123456789"] {
        let mut session = Session::replay(SessionOptions {
            columns: 8,
            rows: 2,
            ..Default::default()
        })?;
        session.feed(b"abcdefgh\x1b]133;C\x07")?;
        session.feed(output.as_bytes())?;
        session.feed(b"\x1b]133;D;0\x07")?;
        assert_eq!(session.last_command_output()?.as_deref(), Some(output));
    }
    Ok(())
}

#[test]
fn output_stops_at_wrap_and_expires_when_pruned() -> Result<()> {
    let mut session = Session::replay(SessionOptions {
        rows: 3,
        columns: 8,
        scrollback_max_lines: Some(1),
        ..Default::default()
    })?;
    session.feed(b"\x1b]133;A\x07\x1b]133;C\x07abcdefgh\x1b]133;D;0\x07")?;
    let command = session.last_command().unwrap();
    let prompt = command.prompt_id.unwrap();
    assert_eq!(session.last_command_output()?.as_deref(), Some("abcdefgh"));
    session.feed(b"\x1b[?1049halt")?;
    assert_eq!(session.last_command_output()?, None);
    session.feed(b"\x1b[?1049l")?;
    assert_eq!(session.last_command_output()?.as_deref(), Some("abcdefgh"));
    // Ghostty prunes complete pages. A narrow grid can fit thousands of rows.
    session.feed(&b"\r\nx".repeat(16_384))?;
    assert!(
        !session
            .read(crate::ReadScope::History, crate::ReadFormat::Plain)?
            .contains("abcdefgh")
    );
    assert_eq!(session.last_command_output()?, None);
    assert!(session.search_commands("abcdefgh")?.is_empty());
    assert!(!session.scroll_to_command(command.id)?);
    assert!(!session.scroll_to_prompt(prompt)?);
    Ok(())
}

#[test]
fn missing_markers_and_empty_output_are_distinct() -> Result<()> {
    let mut session = Session::replay(SessionOptions::default())?;
    session.feed(b"unmarked\x1b]133;D;0\x07")?;
    assert_eq!(session.last_command_output()?, None);
    assert!(session.search_commands("unmarked")?.is_empty());
    session.feed(b"\x1b]133;C\x07\x1b]133;D;0\x07")?;
    assert_eq!(session.last_command_output()?.as_deref(), Some(""));
    Ok(())
}

#[test]
fn command_search_reads_only_explicit_retained_output() -> Result<()> {
    let mut session = Session::replay(SessionOptions {
        rows: 3,
        columns: 40,
        event_retention: Some(32),
        ..Default::default()
    })?;
    session.feed(b"outside\r\n\x1b]133;A\x07prompt-secret \x1b]133;B\x07input-secret\r\n\x1b]133;C;cmdline_url=marker-secret\x07alpha needle\r\nbeta needle\x1b]133;D;7;err=error-secret\x07")?;
    let first = session.last_command().unwrap();
    session.feed(
        b"\r\n\x1b]133;A\x07$ \x1b]133;B\x07next\r\n\x1b]133;C\x07second needle\x1b]133;D;0\x07",
    )?;
    let second = session.last_command().unwrap();
    session.feed(b"\r\n\x1b]133;A\x07$ \x1b]133;C\x07unfinished needle")?;
    assert_eq!(session.search_commands("needle")?, vec![first, second]);
    assert_eq!(session.search_commands("needle\nbeta")?, vec![first]);
    for excluded in [
        "",
        "outside",
        "prompt-secret",
        "input-secret",
        "marker-secret",
        "error-secret",
        "unfinished",
        "Needle",
    ] {
        assert!(session.search_commands(excluded)?.is_empty(), "{excluded}");
    }
    assert_eq!(session.info().viewport_offset, 0);
    assert!(session.selection_text()?.is_empty());
    let history = format!("{:?}", &*session.command_history());
    let events = serde_json::to_string(&session.events(0)?).unwrap();
    for private in ["input-secret", "marker-secret", "error-secret"] {
        assert!(!history.contains(private));
        assert!(!events.contains(private));
    }
    session.feed(b"\x1b[?1049h")?;
    assert!(session.search_commands("needle")?.is_empty());
    session.feed(b"\x1b[?1049l")?;
    assert_eq!(session.search_commands("needle")?, vec![first, second]);
    session.feed(b"\x1bc")?;
    assert!(session.search_commands("needle")?.is_empty());
    Ok(())
}

#[test]
fn command_and_prompt_navigation_follow_retained_native_anchors() -> Result<()> {
    let mut session = Session::replay(SessionOptions {
        rows: 3,
        columns: 24,
        ..Default::default()
    })?;
    session.feed(b"\x1b]133;A\x07first-prompt\r\n\x1b]133;B\x07input\r\n\x1b]133;C\x07first-output\r\n\x1b]133;D;9\x07")?;
    let first = session.last_command().unwrap();
    let first_prompt = first.prompt_id.unwrap();
    session.feed(b"\x1b]133;A\x07second-prompt\r\n\x1b]133;B\x07input\r\n\x1b]133;C\x07second-output\r\n\x1b]133;D;0\x07")?;
    let second = session.last_command().unwrap();
    let second_prompt = second.prompt_id.unwrap();
    session.feed(b"\x1b]133;A\x07third-prompt\r\n\x1b]133;B\x07input\r\n\x1b]133;C\x07third-output\r\n\x1b]133;D;2\x07tail\r\nend")?;
    let third = session.last_command().unwrap();
    assert_eq!(session.previous_command(second.id), Some(first));
    assert_eq!(session.next_command(second.id), Some(third));
    assert_eq!(session.previous_failure(third.id), Some(first));
    assert_eq!(session.next_failure(first.id), Some(third));
    assert_eq!(
        session.previous_prompt(second_prompt).unwrap().id,
        first_prompt
    );
    assert_eq!(session.next_prompt(first_prompt).unwrap().id, second_prompt);
    assert!(session.scroll_to_prompt(first_prompt)?);
    assert!(
        session
            .read(crate::ReadScope::Viewport, crate::ReadFormat::Plain)?
            .starts_with("first-prompt")
    );
    assert!(session.scroll_to_command(second.id)?);
    assert!(
        session
            .read(crate::ReadScope::Viewport, crate::ReadFormat::Plain)?
            .starts_with("second-output")
    );
    assert!(session.selection_text()?.is_empty());
    let offset = session.info().viewport_offset;
    assert!(!session.scroll_to_command(CommandId(u64::MAX))?);
    assert!(!session.scroll_to_prompt(PromptId(u64::MAX))?);
    assert_eq!(session.info().viewport_offset, offset);
    session.feed(b"\x1b[?1049h")?;
    assert!(!session.scroll_to_command(first.id)?);
    assert!(!session.scroll_to_prompt(first_prompt)?);
    session.feed(b"\x1b[?1049l\x1bc")?;
    assert!(!session.scroll_to_command(first.id)?);
    assert!(!session.scroll_to_prompt(first_prompt)?);
    Ok(())
}

#[test]
fn cursor_return_does_not_prove_empty_output() -> Result<()> {
    for chunks in [1, usize::MAX] {
        let mut session = Session::replay(SessionOptions::default())?;
        let output = b"\x1b]133;C\x07hello\r\x1b]133;D\x07";
        for chunk in output.chunks(chunks.min(output.len())) {
            session.feed(chunk)?;
        }
        assert_eq!(session.last_command_output()?, None);
        session.feed(b"\x1b]133;C\x1b\\\r\x1b]133;D\x1b\\")?;
        assert_eq!(session.last_command_output()?.as_deref(), Some(""));
    }
    Ok(())
}
