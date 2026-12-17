use super::*;
use crate::{
    Session, SessionOptions,
    document::{ExportPrivacy, Options, OutputComparison},
};
use std::time::Duration;

fn session(options: Options) -> Result<Session> {
    let mut session = Session::replay(SessionOptions::default())?;
    session.start_document(options)?;
    Ok(session)
}

fn append(session: &mut Session, text: &str, code: i32) -> Result<()> {
    session.feed(format!("\r\n\x1b]133;C\x07{text}\x1b]133;D;{code}\x07").as_bytes())
}

#[test]
fn query_pagination_binds_filters_and_excludes_later_appends() -> Result<()> {
    let mut session = session(Options::default())?;
    append(&mut session, "héllo one", 1)?;
    append(&mut session, "héllo two", 0)?;
    append(&mut session, "héllo three", 2)?;
    let query = Query {
        literal: Some("héllo".into()),
        exit: ExitFilter::Failure,
        ..Query::default()
    };
    let first = session
        .document()
        .unwrap()
        .page(&query, None, 1)?
        .next
        .unwrap();
    let first: PageCursor = serde_json::from_slice(&serde_json::to_vec(&first)?)?;
    append(&mut session, "héllo later", 3)?;
    let document = session.stop_document().unwrap();
    let last = document.page(&query, Some(&first), 1)?;
    assert_eq!(last.commands[0].output.text(), Some("héllo three"));
    assert!(last.next.is_none());
    let other = Query {
        order: Order::NewestFirst,
        ..query.clone()
    };
    assert!(document.page(&other, Some(&first), 1).is_err());
    assert_eq!(
        document.page(&other, None, 2)?.commands[0].output.text(),
        Some("héllo later")
    );
    assert!(document.page(&query, None, 0).is_err());
    let second = document.commands().nth(1).unwrap().reference;
    assert_eq!(
        document
            .navigate(second, Navigation::Next, &query)
            .unwrap()
            .output
            .text(),
        Some("héllo three")
    );
    assert_eq!(
        document
            .navigate(second, Navigation::Previous, &query)
            .unwrap()
            .output
            .text(),
        Some("héllo one")
    );
    let mut foreign = second;
    foreign.document = uuid::Uuid::new_v4();
    assert!(
        document
            .navigate(foreign, Navigation::First, &query)
            .is_none()
    );
    let bounded = Query {
        after: Some(second),
        before: Some(document.commands().last().unwrap().reference),
        ..Query::default()
    };
    assert_eq!(document.query(&bounded).count(), 1);
    Ok(())
}

#[test]
fn subscriptions_coalesce_eviction_privacy_and_close_without_lost_wakeups() -> Result<()> {
    let mut session = session(Options {
        max_commands: 1,
        ..Options::default()
    })?;
    let mut subscription = session.document().unwrap().subscribe(Query::default());
    assert!(subscription.wait_for_change(Some(Duration::ZERO)));
    assert!(
        session
            .document()
            .unwrap()
            .changes(&mut subscription)?
            .added
            .is_empty()
    );
    assert!(!subscription.wait_for_change(Some(Duration::ZERO)));
    append(&mut session, "first", 0)?;
    let first = session
        .document()
        .unwrap()
        .changes(&mut subscription)?
        .added[0];
    let waiter = std::thread::spawn(move || {
        let ready = subscription.wait_for_change(Some(Duration::from_secs(1)));
        (ready, subscription)
    });
    append(&mut session, "second", 1)?;
    let (ready, mut subscription) = waiter.join().unwrap();
    assert!(ready);
    let changes = session.document().unwrap().changes(&mut subscription)?;
    assert_eq!(changes.removed, vec![first]);
    assert_eq!(changes.added.len(), 1);
    assert_eq!(changes.gaps.evicted_commands, 1);
    session.set_document_capture(false);
    assert!(subscription.wait_for_change(Some(Duration::ZERO)));
    assert!(
        !session
            .document()
            .unwrap()
            .changes(&mut subscription)?
            .capturing
    );
    let mut document = session.stop_document().unwrap();
    document.clear();
    assert_eq!(document.changes(&mut subscription)?.removed.len(), 1);
    drop(document);
    assert!(subscription.is_closed());
    assert!(!subscription.wait_for_change(Some(Duration::ZERO)));
    Ok(())
}

#[test]
fn export_redacts_snapshots_and_output_and_enforces_encoded_size() -> Result<()> {
    let mut session = session(Options {
        capture_screens: true,
        ..Options::default()
    })?;
    append(&mut session, "private héllo", 0)?;
    let document = session.stop_document().unwrap();
    let query = Query::default();
    let metadata = document.export_json(&query, ExportPrivacy::default(), 4096)?;
    let value: serde_json::Value = serde_json::from_slice(&metadata)?;
    assert_eq!(value["commands"][0]["output"]["value"], "privacy");
    assert_eq!(value["commands"][0]["screen"]["value"], "privacy");
    assert!(!String::from_utf8(metadata)?.contains("private"));
    let privacy = ExportPrivacy {
        output: true,
        screens: false,
    };
    let bytes = document.export_json(&query, privacy, 4096)?;
    assert!(String::from_utf8(bytes.clone())?.contains("private héllo"));
    assert_eq!(document.export_json(&query, privacy, bytes.len())?, bytes);
    assert!(
        document
            .export_json(&query, privacy, bytes.len() - 1)
            .is_err()
    );
    Ok(())
}

#[test]
fn history_search_and_comparison_keep_source_and_unicode_boundaries() -> Result<()> {
    let mut first = session(Options::default())?;
    let mut second = session(Options::default())?;
    append(&mut first, "aéz", 0)?;
    append(&mut second, "aêz", 2)?;
    let first_id = first.id();
    let second_id = second.id();
    let first = first.stop_document().unwrap();
    let second = second.stop_document().unwrap();
    let query = Query {
        literal: Some("z".into()),
        ..Query::default()
    };
    let hits: Vec<_> = search_history([(first_id, &first), (second_id, &second)], &query).collect();
    assert_eq!(
        hits.iter().map(|hit| hit.source).collect::<Vec<_>>(),
        vec![first_id, second_id]
    );
    let comparison = hits[0].command.compare(hits[1].command);
    assert_eq!(
        comparison.output,
        OutputComparison::Changed {
            before: 1..3,
            after: 1..3
        }
    );
    assert!(comparison.exit_code_changed);
    assert!(
        first
            .compare(hits[0].command.reference, hits[1].command.reference)
            .is_none()
    );
    Ok(())
}
