use super::*;
use crate::{Session, SessionOptions};

#[test]
fn restart_keeps_only_consented_results_with_original_references() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("history.redb");
    let archive = Archive::open(&path, ArchiveLimits::default())?;
    let mut source = Session::replay(SessionOptions::default())?;
    source.start_archived_document(Default::default(), &archive)?;
    source.feed(b"\x1b]133;C\x07public\x1b]133;D;7\x07\r\n")?;
    let reference = source
        .document()
        .unwrap()
        .commands()
        .next()
        .unwrap()
        .reference;
    source.feed(b"\x1b]133;C\x07secret")?;
    source.set_document_capture(false);
    source.feed(b"\x1b]133;D;0\x07")?;
    let source_id = source.id();
    drop(source);
    archive.flush()?;
    drop(archive);
    let archive = Archive::open(&path, ArchiveLimits::default())?;
    let entries = archive.page(0, 256)?;
    assert_eq!(entries.len(), 1);
    let (cursor, entry) = &entries[0];
    assert_eq!(entry.source, source_id);
    assert_eq!(entry.reference, reference);
    assert_eq!(entry.output.text(), Some("public"));
    assert_eq!(entry.exit_code, Some(7));
    let mut next = Session::replay(SessionOptions::default())?;
    next.start_archived_document(Default::default(), &archive)?;
    next.feed(b"\x1b]633;C\x07new\x1b]633;D;0\x07")?;
    archive.flush()?;
    let later = archive.page(*cursor, 1)?;
    assert_eq!(later[0].1.source, next.id());
    assert_ne!(later[0].1.source, source_id);
    assert_eq!(later[0].1.output.text(), Some("new"));
    drop(next);
    drop(archive);
    let archive = Archive::open(
        &path,
        ArchiveLimits {
            max_commands: 1,
            ..Default::default()
        },
    )?;
    assert_eq!(archive.page(0, 2)?[0].0, later[0].0);
    assert!(archive.page(later[0].0, 2)?.is_empty());
    Ok(())
}

#[test]
fn archive_failure_never_interrupts_the_terminal() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("history.redb");
    let archive = Archive::open(
        &path,
        ArchiveLimits {
            max_bytes: 1,
            ..Default::default()
        },
    )?;
    let mut session = Session::replay(SessionOptions::default())?;
    session.start_archived_document(Default::default(), &archive)?;
    session.feed(b"\x1b]133;C\x07abc\x1b]133;D;0\x07")?;
    assert!(archive.flush().is_err());
    session.feed(b"still alive")?;
    assert!(session.read("screen", "plain")?.contains("still alive"));
    assert!(archive.page(0, 1)?.is_empty());
    Ok(())
}

#[test]
fn shared_or_redirected_history_is_rejected() -> Result<()> {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let dir = tempfile::tempdir()?;
    assert!(Archive::open(dir.path(), ArchiveLimits::default()).is_err());
    let missing_parent = dir.path().join("missing").join("history.redb");
    assert!(Archive::open(&missing_parent, ArchiveLimits::default()).is_err());
    assert!(!missing_parent.parent().unwrap().exists());
    let path = dir.path().join("history.redb");
    let file = std::fs::File::create(&path)?;
    file.set_permissions(std::fs::Permissions::from_mode(0o644))?;
    assert!(Archive::open(&path, ArchiveLimits::default()).is_err());
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    let link = dir.path().join("alias");
    symlink(&path, &link)?;
    assert!(Archive::open(link, ArchiveLimits::default()).is_err());
    std::fs::hard_link(&path, dir.path().join("hardlink"))?;
    assert!(Archive::open(path, ArchiveLimits::default()).is_err());
    assert_eq!(file.metadata()?.len(), 0);
    Ok(())
}

#[test]
fn archived_capture_never_backfills_nested_ancestor_output() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let archive = Archive::open(dir.path().join("history.redb"), ArchiveLimits::default())?;
    let mut session = Session::replay(SessionOptions::default())?;
    session.feed(
        concat!(
            "\x1b]133;C\x07root-secret\r\n",
            "\x1b]3008;start=outer;type=shell\x07",
            "\x1b]133;C\x07outer-secret\r\n",
            "\x1b]3008;start=inner;type=shell\x07",
            "\x1b]133;C\x07inner-secret\r\n",
        )
        .as_bytes(),
    )?;
    session.start_archived_document(Default::default(), &archive)?;
    session.feed(
        concat!(
            "\x1b]133;D;0\x07\x1b]3008;end=inner\x07",
            "outer-after\r\n\x1b]133;D;0\x07\x1b]3008;end=outer\x07",
            "root-after\r\n\x1b]133;D;0\x07",
            "\r\n\x1b]133;C\x07public\x1b]133;D;0\x07",
        )
        .as_bytes(),
    )?;
    archive.flush()?;
    let entries = archive.page(0, 16)?;
    assert_eq!(entries.len(), 4);
    for (_, entry) in &entries[..3] {
        assert_eq!(
            entry.output,
            crate::document::Output::Unavailable(crate::document::Unavailable::MissingStart),
        );
    }
    assert_eq!(entries[3].1.output.text(), Some("public"));
    Ok(())
}
