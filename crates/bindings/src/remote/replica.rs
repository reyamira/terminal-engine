//! Snapshot request cursors before waiting; apply replies only on the owner thread.
use super::*;
use std::cell::RefCell;
use terminal_engine_remote::{Change, SessionId, Update};
use tokio::sync::watch;

pub(crate) struct SharedReplica {
    state: RefCell<(Option<SessionId>, Replica)>,
    changed: watch::Sender<()>,
    // Direct attachment changes serialize with request snapshots, not idle reads.
    pub(crate) attachment: AsyncMutex<()>,
    #[cfg(test)]
    pub(crate) waiting: RefCell<Option<std::sync::mpsc::SyncSender<()>>>,
}

impl SharedReplica {
    pub(crate) fn new(session: Option<SessionId>) -> Self {
        Self {
            state: RefCell::new((session, Replica::new())),
            changed: watch::channel(()).0,
            attachment: AsyncMutex::new(()),
            #[cfg(test)]
            waiting: RefCell::new(None),
        }
    }

    /// Local restored state only; never a measurement of live host resources or authority.
    pub(crate) fn diagnostics(&self) -> Result<serde_json::Value> {
        let state = self.state.borrow();
        let replica = &state.1;
        let session = replica
            .session()
            .ok()
            .map(|session| serde_json::to_value(session.diagnostics()))
            .transpose()
            .map_err(failed)?;
        Ok(serde_json::json!({
            "scope": "local_replica",
            "bound": state.0.is_some(),
            "initialized": replica.cursor().is_some(),
            "sequence": replica.cursor().map(|cursor| cursor.sequence),
            "visible_only": replica.cursor().map(|cursor| cursor.is_projected()),
            "exited": replica.is_exited(),
            "output_drained": replica.output_drained(),
            "session": session,
        }))
    }

    pub(crate) fn reset(&self, session: Option<SessionId>) {
        *self.state.borrow_mut() = (session, Replica::new());
        self.changed.send_replace(());
    }

    pub(crate) async fn synchronize<F, Fut>(
        &self,
        watch: bool,
        call: F,
    ) -> Result<RemoteObservation>
    where
        F: FnOnce(Request) -> Fut,
        Fut: Future<Output = terminal_engine_remote::Result<Response>>,
    {
        let attachment = self.attachment.lock().await;
        let mut changed = self.changed.subscribe();
        let (since, watch) = {
            // Revalidate access even after exit. A completed session has no
            // future events to wake a watch, so request a regular sync instead.
            let state = self.state.borrow();
            (state.1.cursor(), watch && !state.1.is_complete())
        };
        drop(attachment);
        let request = match (watch, since) {
            (true, Some(since)) => Request::Watch { since },
            _ => Request::Sync { since },
        };
        #[cfg(test)]
        let call = |request| async move {
            let mut response = std::pin::pin!(call(request));
            std::future::poll_fn(|cx| {
                let result = response.as_mut().poll(cx);
                if watch && since.is_some() && result.is_pending() {
                    if let Some(waiting) = self.waiting.borrow_mut().take() {
                        let _ = waiting.send(());
                    }
                }
                result
            })
            .await
        };
        let response = tokio::select! {
            biased;
            _ = changed.changed() => return Err(failed("attachment changed during observation")),
            response = call(request) => response.map_err(remote)?,
        };
        let Response::Update(update) = response else {
            return Err(unexpected(response));
        };
        let mut state = self.state.borrow_mut();
        if state
            .0
            .is_some_and(|session| session != update.cursor.session)
        {
            return Err(failed("terminal update belongs to another session"));
        }
        let switching = state
            .1
            .cursor()
            .is_some_and(|current| current.is_projected() != update.cursor.is_projected());
        let outcome = if switching {
            // Never merge a delta or an overlapping initial read across grants.
            if since.is_none() || !matches!(update.change, Change::Full(_)) {
                return Err(failed("projection change requires a fresh checkpoint"));
            }
            let outcome = state.1.apply(update).map_err(remote)?;
            // The owner applies replies serially. Invalidate requests started
            // under the old grant before another ready reply can be selected.
            self.changed.send_replace(());
            outcome
        } else {
            apply(&mut state.1, since, update)?
        };
        replica_observation(&mut state.1, outcome)
    }
}

fn apply(replica: &mut Replica, since: Option<Cursor>, mut update: Update) -> Result<SyncOutcome> {
    if let Some(current) = replica.cursor() {
        if current.session != update.cursor.session {
            return Err(failed("terminal update belongs to another session"));
        }
        // Another request can already have applied all or part of this reply.
        if update.cursor.sequence < current.sequence
            || (update.cursor.sequence == current.sequence && since != Some(current))
        {
            return Ok(SyncOutcome::Unchanged);
        }
        if let Change::Delta(events) = &mut update.change {
            let base = since.ok_or_else(|| failed("delta requires a request cursor"))?;
            if base.session != current.session || base.sequence > current.sequence {
                return Err(failed("terminal update has an invalid base"));
            }
            let overlap = current.sequence - base.sequence;
            if overlap > events.len() as u64 {
                return Err(failed("terminal update has an invalid range"));
            }
            events.drain(..overlap as usize);
        }
    }
    replica.apply(update).map_err(remote)
}

#[cfg(test)]
mod tests {
    use super::*;
    use terminal_engine::persistence::{Checkpoint, Metadata, Options};
    use terminal_engine_remote::Delta;

    fn checkpoint() -> Update {
        let mut source = terminal_engine::Session::replay(Default::default()).unwrap();
        source.feed(b"base").unwrap();
        let metadata = Metadata::capture(&source, 0);
        let checkpoint = Checkpoint::capture(&mut source, metadata, None, &Options::default())
            .unwrap()
            .into_bytes();
        let cursor = Cursor {
            session: source.id(),
            sequence: 10,
        };
        Update {
            cursor,
            change: Change::Full(checkpoint),
            exit_code: None,
            drained: false,
            exited: false,
        }
    }

    #[tokio::test]
    async fn a_delayed_checkpoint_cannot_restore_the_previous_projection() {
        let full = checkpoint();
        let mut view = full.clone();
        view.cursor.sequence |= 1 << 52;
        assert!(view.cursor.is_projected());
        let shared = SharedReplica::new(Some(full.cursor.session));
        shared
            .synchronize(false, |_| async { Ok(Response::Update(view.clone())) })
            .await
            .unwrap();

        // Start under the restricted grant; deliver its response only once a
        // new full checkpoint has already replaced the restricted replica.
        let (send, receive) = tokio::sync::oneshot::channel();
        let delayed = shared.synchronize(true, |_| async {
            receive.await.unwrap();
            Ok(Response::Update(view))
        });
        let expected = full.cursor;
        let (late, upgraded) = tokio::join!(biased;
            delayed,
            async {
                let result = shared.synchronize(false, |_| async {
                    Ok(Response::Update(full))
                }).await;
                send.send(()).unwrap();
                result
            }
        );
        assert_eq!(upgraded.unwrap().cursor.sequence, expected.sequence);
        assert!(matches!(late, Err(RemoteError::Failed { .. })));
        assert_eq!(shared.state.borrow().1.cursor(), Some(expected));
    }

    #[test]
    fn overlapping_replies_do_not_duplicate_output_or_roll_back_the_cursor() {
        let full = checkpoint();
        let cursor = full.cursor;
        let mut replica = Replica::new();
        apply(&mut replica, None, full.clone()).unwrap();
        let delta = |sequence, output: &[&[u8]]| Update {
            cursor: Cursor { sequence, ..cursor },
            change: Change::Delta(
                output
                    .iter()
                    .map(|bytes| Delta::Output(bytes.to_vec()))
                    .collect(),
            ),
            exit_code: None,
            drained: false,
            exited: false,
        };
        apply(&mut replica, Some(cursor), delta(11, &[b"A"])).unwrap();
        apply(&mut replica, Some(cursor), delta(12, &[b"A", b"B"])).unwrap();
        apply(&mut replica, Some(cursor), full).unwrap();
        apply(&mut replica, Some(cursor), delta(11, &[b"A"])).unwrap();
        let observation = replica_observation(&mut replica, SyncOutcome::Unchanged).unwrap();
        assert_eq!(observation.cursor.sequence, 12);
        assert!(observation.observation.text.contains("baseAB"));
        assert!(!observation.observation.text.contains("baseAAB"));
    }

    #[tokio::test]
    async fn same_cursor_checkpoint_reports_replacement_instead_of_unchanged() {
        let full = checkpoint();
        let shared = SharedReplica::new(Some(full.cursor.session));
        let first = shared
            .synchronize(false, |_| async { Ok(Response::Update(full.clone())) })
            .await
            .unwrap();
        let local = shared.state.borrow().1.session().unwrap().id();
        let replacement = shared
            .synchronize(false, |_| async { Ok(Response::Update(full)) })
            .await
            .unwrap();
        assert_eq!(replacement.cursor.sequence, first.cursor.sequence);
        assert_eq!(replacement.outcome, RemoteSyncOutcome::Full);
        assert_ne!(shared.state.borrow().1.session().unwrap().id(), local);
    }

    #[test]
    fn replica_diagnostics_omit_content_and_source_identity() {
        let shared = SharedReplica::new(None);
        let empty = shared.diagnostics().unwrap();
        assert!(empty["session"].is_null());
        assert_eq!(empty["initialized"], false);
        let full = checkpoint();
        let session = full.cursor.session;
        shared.state.borrow_mut().1.apply(full).unwrap();
        let snapshot = shared.diagnostics().unwrap();
        assert_eq!(snapshot["scope"], "local_replica");
        assert_eq!(snapshot["initialized"], true);
        let text = serde_json::to_string(&snapshot).unwrap();
        assert!(!text.contains("base"));
        assert!(!text.contains(&session.to_string()));
    }
}
