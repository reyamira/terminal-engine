use super::*;
use crate::{
    Session, SessionOptions,
    document::{ExportPrivacy, Options, Output, OutputWindow},
};

fn session() -> Result<Session> {
    let mut session = Session::replay(SessionOptions::default())?;
    session.start_document(Options::default())?;
    Ok(session)
}

#[test]
fn compound_filters_keep_explicit_relationships_and_unknown_results() -> Result<()> {
    let mut first = session()?;
    first.feed(
        concat!(
            "\x1b]133;A\x07\x1b]133;C\x07root\r\n",
            "\x1b]3008;start=child;type=shell\x07",
            "\x1b]133;A\x07\x1b]133;C\x07héllo failure\x1b]133;D;7\x07",
            "\x1b]3008;end=child\x07\x1b]133;D;0\x07",
            "\r\n\x1b]133;C\x07unfinished\x1b]133;A\x07",
        )
        .as_bytes(),
    )?;
    let document = first.document().unwrap();
    let child = document.commands().next().unwrap();
    let root = document.commands().nth(1).unwrap();
    let unfinished = document.commands().last().unwrap();
    assert_eq!(child.parent(), Some(root.key()));
    assert!(child.execution.prompt_id.is_some());
    assert!(child.result().metadata.unwrap().duration.is_some());
    assert_eq!(unfinished.result().outcome, Outcome::Unknown);
    assert!(unfinished.result().diagnostics.incomplete);
    assert!(unfinished.result().diagnostics.exit_status_unknown);
    assert_eq!(
        unfinished.result().diagnostics.output_unavailable,
        Some(Unavailable::MissingCompletion)
    );

    let query = HistoryQuery {
        filter: Filter::All(vec![
            Filter::ChildOf(root.key()),
            Filter::Protocol(child.protocol),
            Filter::Prompt {
                document: child.reference.document,
                prompt_id: child.execution.prompt_id.unwrap(),
            },
            Filter::Any(vec![
                Filter::Outcome(Outcome::Failure),
                Filter::Outcome(Outcome::Unknown),
            ]),
            Filter::Not(Box::new(Filter::Match(Query {
                literal: Some("secret".into()),
                ..Query::default()
            }))),
            Filter::Duration {
                minimum: Some(Duration::ZERO),
                maximum: None,
            },
        ]),
        order: Order::NewestFirst,
    };
    let query: HistoryQuery = serde_json::from_slice(&serde_json::to_vec(&query)?)?;
    assert_eq!(
        document.query_history(&query)?.next().unwrap().key(),
        child.key()
    );
    let mut second = session()?;
    second.feed(b"\x1b]133;C\x07different document\x1b]133;D;7\x07")?;
    let second_document = second.document().unwrap();
    let sources = [(first.id(), &*document), (second.id(), &*second_document)];
    let hits: Vec<_> = search_history_query(sources, &query)?.collect();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].source, first.id());

    let bounded = child.bounded_result(0, 2)?;
    match bounded.output {
        OutputWindow::Available {
            text, range, next, ..
        } => {
            assert_eq!(text, "h");
            assert_eq!(range, 0..1);
            assert_eq!(next, Some(1));
        }
        _ => panic!("retained output expected"),
    }
    assert!(child.output.window(2, 8).is_err());
    assert!(child.output.window(1, 1).is_err());
    assert!(child.output.window(1000, 8).is_err());
    let wire: serde_json::Value = serde_json::from_slice(&document.to_json()?)?;
    assert_eq!(wire["commands"][0]["result"]["outcome"], "failure");
    let redacted: serde_json::Value = serde_json::from_slice(&document.export_json(
        &Query::default(),
        ExportPrivacy::default(),
        16 * 1024,
    )?)?;
    assert_eq!(
        redacted["commands"][0]["result"]["diagnostics"]["output_unavailable"],
        "privacy"
    );
    Ok(())
}

#[test]
fn history_scan_cursors_bound_work_and_exclude_appends() -> Result<()> {
    let mut session = session()?;
    session.feed(b"\x1b]133;C\x07pass\x1b]133;D;0\x07\r\n\x1b]133;C\x07failure\x1b]133;D;2\x07")?;
    let query = HistoryQuery {
        filter: Filter::Outcome(Outcome::Failure),
        ..HistoryQuery::default()
    };
    let cursor: HistoryCursor = {
        let document = session.document().unwrap();
        let first = document.history_page(&query, None, 1, 1)?;
        assert_eq!(first.scanned, 1);
        assert!(first.commands.is_empty());
        serde_json::from_slice(&serde_json::to_vec(&first.next.unwrap())?)?
    };
    session.feed(b"\r\n\x1b]133;C\x07later failure\x1b]133;D;9\x07")?;
    let document = session.document().unwrap();
    let last = document.history_page(&query, Some(&cursor), 1, 1)?;
    assert_eq!(last.commands[0].exit_code, Some(2));
    assert!(last.next.is_none());
    let reverse = HistoryQuery {
        order: Order::NewestFirst,
        ..query.clone()
    };
    assert!(
        document
            .history_page(&reverse, Some(&cursor), 1, 1)
            .is_err()
    );
    let newest = document.history_page(&reverse, None, 1, 1)?;
    assert_eq!(newest.commands[0].exit_code, Some(9));
    let prior = document.history_page(&reverse, newest.next.as_ref(), 1, 1)?;
    assert_eq!(prior.commands[0].exit_code, Some(2));
    assert!(document.history_page(&query, None, 1, 0).is_err());
    let mut deep = Filter::default();
    for _ in 0..16 {
        deep = Filter::Not(Box::new(deep));
    }
    assert!(
        HistoryQuery {
            filter: deep,
            ..HistoryQuery::default()
        }
        .validate()
        .is_err()
    );
    assert!(
        HistoryQuery {
            filter: Filter::Any(vec![Filter::default(); 256]),
            ..HistoryQuery::default()
        }
        .validate()
        .is_err()
    );
    Ok(())
}

#[test]
fn unavailable_output_never_becomes_an_empty_window_or_guessed_diagnostic() -> Result<()> {
    let output = Output::Unavailable(Unavailable::Capacity);
    assert!(matches!(
        output.window(0, 0)?,
        OutputWindow::Unavailable {
            reason: Unavailable::Capacity
        }
    ));
    let empty = Output::Available(String::new());
    assert!(matches!(
        empty.window(0, 0)?,
        OutputWindow::Available {
            text: "",
            next: None,
            ..
        }
    ));
    Ok(())
}

#[cfg(feature = "history-store")]
#[test]
fn legacy_archive_records_keep_unknown_execution_evidence() -> Result<()> {
    use crate::document::{ArchivedCommand, ArchivedExecution};
    let mut session = session()?;
    session.feed(b"\x1b]133;C\x07old output\x1b]133;D;3\x07")?;
    let document = session.document().unwrap();
    let command = document.commands().next().unwrap();
    let legacy = ArchivedCommand {
        source: session.id(),
        reference: command.reference,
        protocol: command.protocol,
        boundary: command.boundary,
        exit_code: command.exit_code,
        output: command.output.clone(),
    };
    let restored: ArchivedExecution = serde_json::from_slice(&serde_json::to_vec(&legacy)?)?;
    assert_eq!(restored.result().outcome, Outcome::Failure);
    assert!(restored.result().metadata.is_none());
    assert!(restored.command_id.is_none());
    Ok(())
}

#[cfg(all(unix, feature = "shared-io"))]
#[test]
fn real_sessions_preserve_results_across_borrowed_and_durable_queries() -> Result<()> {
    use crate::Scheduler;
    use std::{process::Command, time::Instant};
    let mut scheduler = Scheduler::default();
    #[cfg(feature = "history-store")]
    let directory = tempfile::tempdir()?;
    #[cfg(feature = "history-store")]
    let archive =
        crate::document::Archive::open(directory.path().join("history.redb"), Default::default())?;
    let mut ids = Vec::new();
    for code in [7, 0] {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", &format!(
            "IFS= read -r ready; printf '\\033]133;A\\007\\033]133;C\\007'; (exit {code}); status=$?; printf 'result-%s\\033]133;D;%s\\007' \"$status\" \"$status\"; exit 0"
        )]);
        let id = scheduler.spawn_command(
            SessionOptions {
                shell_integration: false,
                ..SessionOptions::default()
            },
            command,
        )?;
        scheduler
            .with_session(id, |session| -> Result<()> {
                #[cfg(feature = "history-store")]
                session.start_archived_document(Options::default(), &archive)?;
                #[cfg(not(feature = "history-store"))]
                session.start_document(Options::default())?;
                session.commit_text("go")?;
                session.key("Enter")?;
                Ok(())
            })
            .unwrap()
            .1?;
        ids.push(id);
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        for update in scheduler.service() {
            if let Some(error) = update.error {
                return Err(error);
            }
        }
        if ids.iter().all(|id| {
            scheduler
                .session(*id)
                .is_some_and(|session| !session.is_alive() && session.output_drained())
        }) {
            break;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(
            !remaining.is_zero() && scheduler.wait(Some(remaining)),
            "PTY output deadline"
        );
    }
    let query = HistoryQuery {
        filter: Filter::Outcome(Outcome::Failure),
        ..HistoryQuery::default()
    };
    let documents: Vec<_> = ids
        .iter()
        .map(|id| scheduler.session(*id).unwrap().document().unwrap())
        .collect();
    let hits: Vec<_> = search_history_query(
        ids.iter()
            .zip(&documents)
            .map(|(id, document)| (*id, &**document)),
        &query,
    )?
    .collect();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].source, ids[0]);
    assert_eq!(hits[0].command.result().exit_code, Some(7));
    assert_eq!(hits[0].command.output.text(), Some("result-7"));
    let key = hits[0].command.key();
    #[cfg(feature = "history-store")]
    {
        archive.flush()?;
        let selected = HistoryQuery {
            filter: Filter::All(vec![
                Filter::Command(key),
                Filter::Outcome(Outcome::Failure),
            ]),
            ..HistoryQuery::default()
        };
        let selected_page = archive.query_history(&selected, &ids, None, 1, 2)?;
        assert_eq!(selected_page.commands[0].1.command.source, ids[0]);
        assert_eq!(
            selected_page.commands[0].1.result(),
            hits[0].command.result()
        );
        drop(hits);
        drop(documents);
        let all = HistoryQuery::default();
        let first = archive.query_history(&all, &ids, None, 1, 1)?;
        let cursor = first.next.unwrap();
        let cursor = serde_json::from_slice(&serde_json::to_vec(&cursor)?)?;
        assert!(
            archive
                .query_history(&all, &ids[1..], Some(&cursor), 1, 1)
                .is_err()
        );
        let last = archive.query_history(&all, &ids, Some(&cursor), 1, 1)?;
        assert_eq!(last.commands.len(), 1);
        assert!(last.next.is_none());
        // Reopening retains execution evidence but invalidates handle-bound cursors.
        drop(scheduler);
        drop(archive);
        let archive = crate::document::Archive::open(
            directory.path().join("history.redb"),
            Default::default(),
        )?;
        assert!(
            archive
                .query_history(&all, &ids, Some(&cursor), 1, 1)
                .is_err()
        );
        let retained = archive.query_history(&selected, &ids, None, 1, 2)?;
        assert_eq!(retained.commands[0].1.command_id, Some(key.command_id));
        assert!(
            retained.commands[0]
                .1
                .result()
                .metadata
                .unwrap()
                .duration
                .is_some()
        );
    }
    #[cfg(not(feature = "history-store"))]
    let _ = key;
    Ok(())
}
