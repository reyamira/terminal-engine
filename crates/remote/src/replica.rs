use crate::{Change, Client, Cursor, Delta, Error, Request, Response, Result, Update};
use terminal_engine::{
    ReplyPolicy, Session, SessionOptions,
    persistence::{Limits, RecoveredSnapshot},
};

/// What a successful synchronization changed in the local replica.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum SyncOutcome {
    /// A checkpoint replaced the local session, even if its cursor did not change.
    /// Rebind session-derived views, renderers, and event subscriptions.
    Full,
    /// Retained changes updated the existing local session.
    Delta,
    /// The local session and lifecycle state did not change.
    Unchanged,
}

/// Local, process-free copy of one trusted host's session. It never answers
/// terminal queries. Only the host can send replies to the PTY.
#[derive(Default)]
pub struct Replica {
    session: Option<Session>,
    cursor: Option<Cursor>,
    exited: bool,
    drained: bool,
    exit_code: Option<i32>,
}

impl Replica {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn cursor(&self) -> Option<Cursor> {
        self.cursor
    }
    pub fn exit_code(&self) -> Option<i32> {
        self.exit_code
    }
    pub fn is_exited(&self) -> bool {
        self.exited
    }
    pub fn output_drained(&self) -> bool {
        self.drained
    }
    pub fn is_complete(&self) -> bool {
        self.exited && self.drained
    }
    pub fn session(&self) -> Result<&Session> {
        self.session
            .as_ref()
            .ok_or_else(|| Error::Invalid("full sync required".into()))
    }

    /// Capture derived local state, not live host authority or host session identity.
    /// The restored session has its own local identity. Use `cursor` for source identity.
    /// Terminal text and child-reported intelligence remain untrusted data.
    pub fn observation(&self) -> Result<terminal_engine::automation::Observation> {
        terminal_engine::automation::Observation::capture(self.session()?).map_err(Error::from)
    }

    /// Request retained changes. A journal gap automatically yields a full checkpoint.
    pub async fn sync(&mut self, client: &Client) -> Result<SyncOutcome> {
        self.receive(client, Request::Sync { since: self.cursor })
            .await
    }

    /// Sleep until a new output, resize or lifecycle event. First call loads full state.
    pub async fn watch(&mut self, client: &Client) -> Result<SyncOutcome> {
        let Some(since) = self.cursor else {
            return self.sync(client).await;
        };
        if self.is_complete() {
            return Ok(SyncOutcome::Unchanged);
        }
        self.receive(client, Request::Watch { since }).await
    }

    async fn receive(&mut self, client: &Client, request: Request) -> Result<SyncOutcome> {
        let Response::Update(update) = client.call(request).await? else {
            return Err(Error::Invalid("expected a terminal update".into()));
        };
        self.apply(update)
    }

    /// Only apply updates from a trusted host. The native snapshot must match
    /// the local build. After a failed incremental update the next sync is full.
    /// A full checkpoint always replaces the session. Rebind its derived handles.
    pub fn apply(&mut self, update: Update) -> Result<SyncOutcome> {
        let next = update.cursor;
        let outcome = match update.change {
            Change::Full(bytes) => {
                let snapshot = RecoveredSnapshot::decode(&bytes, None, &Limits::default())?;
                if snapshot.metadata().source_session_id != next.session {
                    return Err(Error::Invalid("checkpoint session mismatch".into()));
                }
                self.session = Some(snapshot.restore({
                    let mut options: SessionOptions = Default::default();
                    options.reply_policy = ReplyPolicy::Disabled;
                    options.event_retention = Some(256);
                    options
                })?);
                SyncOutcome::Full
            }
            Change::Delta(events) => {
                let unchanged = events.is_empty()
                    && self.exited == update.exited
                    && self.drained == update.drained
                    && self.exit_code == update.exit_code;
                // Do not let partial application or a stale range become a new base.
                let previous = self.cursor.take();
                let mut session = self
                    .session
                    .take()
                    .ok_or_else(|| Error::Invalid("delta requires a full sync".into()))?;
                if !previous.is_some_and(|c| {
                    c.session == next.session
                        && c.sequence.checked_add(events.len() as u64) == Some(next.sequence)
                }) {
                    return Err(Error::Invalid("non-contiguous terminal update".into()));
                }
                for event in events {
                    match event {
                        Delta::Output(data) => {
                            session.feed(&data)?;
                        }
                        Delta::Resize {
                            columns,
                            rows,
                            cell_width,
                            cell_height,
                        } => {
                            session.resize(columns, rows, cell_width, cell_height)?;
                        }
                        Delta::Exit { .. } | Delta::Drained => {}
                    }
                }
                self.session = Some(session);
                if unchanged {
                    SyncOutcome::Unchanged
                } else {
                    SyncOutcome::Delta
                }
            }
        };
        self.cursor = Some(next);
        self.exited = update.exited;
        self.drained = update.drained;
        self.exit_code = update.exit_code;
        Ok(outcome)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use terminal_engine::persistence::{Checkpoint, Metadata, Options};

    #[test]
    fn same_cursor_checkpoint_replaces_session_but_empty_delta_does_not() {
        let mut source = Session::replay(Default::default()).unwrap();
        source.feed(b"snapshot").unwrap();
        let metadata = Metadata::capture(&source, 0);
        let checkpoint = Checkpoint::capture(&mut source, metadata, None, &Options::default())
            .unwrap()
            .into_bytes();
        let update = Update {
            cursor: Cursor {
                session: source.id(),
                sequence: 0,
            },
            change: Change::Full(checkpoint),
            exited: false,
            drained: false,
            exit_code: None,
        };
        let mut replica = Replica::new();
        assert_eq!(replica.apply(update.clone()).unwrap(), SyncOutcome::Full);
        let first = replica.session().unwrap().id();
        assert_eq!(replica.apply(update.clone()).unwrap(), SyncOutcome::Full);
        let replacement = replica.session().unwrap().id();
        assert_ne!(first, replacement);
        assert_eq!(replica.cursor(), Some(update.cursor));
        assert_eq!(
            replica
                .apply(Update {
                    change: Change::Delta(Vec::new()),
                    ..update.clone()
                })
                .unwrap(),
            SyncOutcome::Unchanged
        );
        assert_eq!(replica.session().unwrap().id(), replacement);
        assert_eq!(
            replica
                .apply(Update {
                    cursor: Cursor {
                        sequence: 1,
                        ..update.cursor
                    },
                    change: Change::Delta(vec![Delta::Output(b"delta".to_vec())]),
                    ..update
                })
                .unwrap(),
            SyncOutcome::Delta
        );
        assert_eq!(replica.session().unwrap().id(), replacement);
    }
}
