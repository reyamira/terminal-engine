use super::*;
use crate::{
    Session, SessionOptions,
    document::{ArchiveLimits, ExitFilter, Order},
};

#[test]
fn filtered_archive_scans_are_bounded_resumable_and_snapshot_ordered() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let archive = Archive::open(dir.path().join("history.redb"), ArchiveLimits::default())?;
    let mut first = Session::replay(SessionOptions::default())?;
    let mut second = Session::replay(SessionOptions::default())?;
    first.start_archived_document(Default::default(), &archive)?;
    second.start_archived_document(Default::default(), &archive)?;
    first.feed(b"\x1b]133;C\x07pass\x1b]133;D;0\x07")?;
    second.feed(b"\x1b]133;C\x07other failure\x1b]133;D;1\x07")?;
    first.feed(b"\r\n\x1b]133;C\x07wanted failure\x1b]133;D;2\x07")?;
    archive.flush()?;
    let query = ArchiveQuery {
        query: Query {
            exit: ExitFilter::Failure,
            ..Query::default()
        },
        sources: vec![first.id()],
    };
    let page = archive.query(&query, None, 1, 1)?;
    assert!(page.commands.is_empty());
    assert_eq!(page.scanned, 1);
    let cursor = page.next.unwrap();
    let cursor: ArchiveCursor = serde_json::from_slice(&serde_json::to_vec(&cursor)?)?;
    first.feed(b"\r\n\x1b]133;C\x07later failure\x1b]133;D;3\x07")?;
    archive.flush()?;
    let middle = archive.query(&query, Some(&cursor), 1, 1)?;
    assert!(middle.commands.is_empty());
    let end = archive.query(&query, middle.next.as_ref(), 1, 1)?;
    assert_eq!(end.commands[0].1.output.text(), Some("wanted failure"));
    assert!(end.next.is_none());
    let reverse = ArchiveQuery {
        query: Query {
            order: Order::NewestFirst,
            ..query.query.clone()
        },
        ..query.clone()
    };
    assert!(archive.query(&reverse, Some(&cursor), 1, 1).is_err());
    let latest = archive.query(&reverse, None, 1, 1)?;
    assert_eq!(latest.commands[0].1.output.text(), Some("later failure"));
    let earlier = archive.query(&reverse, latest.next.as_ref(), 1, 1)?;
    assert_eq!(earlier.commands[0].1.output.text(), Some("wanted failure"));
    assert!(archive.query(&query, None, 257, 1).is_err());
    assert!(archive.query(&query, None, 1, 0).is_err());
    Ok(())
}
