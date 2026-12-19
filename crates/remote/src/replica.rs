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
    image_cache: crate::images::Cache,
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
        let records = if let Some(plan) = self.image_plan(&update) {
            if client
                .negotiated_protocol()
                .await?
                .capabilities
                .supports(crate::images::OPERATION)
            {
                match client.images(plan, &mut self.image_cache).await {
                    Ok(records) => records,
                    Err(error) => {
                        self.invalidate();
                        return Err(error);
                    }
                }
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };
        self.apply_image_records(update, records)
    }

    /// Only apply updates from a trusted host. The native snapshot must match
    /// the local build. After a failed incremental update the next sync is full.
    /// A full checkpoint always replaces the session. Rebind its derived handles.
    pub fn apply(&mut self, update: Update) -> Result<SyncOutcome> {
        self.apply_image_records(update, Vec::new())
    }

    pub(crate) fn image_plan(&self, update: &Update) -> Option<crate::images::Plan> {
        let since = self.cursor?;
        if since.is_projected()
            || update.cursor.is_projected()
            || since.session != update.cursor.session
            || since.sequence >= update.cursor.sequence
            || !matches!(&update.change, Change::Delta(events)
                if events.iter().any(|event| matches!(event, Delta::OutputWithImages(_))))
        {
            return None;
        }
        Some(crate::images::Plan {
            since,
            next: update.cursor,
            known: self.image_cache.ids(),
        })
    }

    pub(crate) fn image_cache(&mut self) -> &mut crate::images::Cache {
        &mut self.image_cache
    }

    pub(crate) fn invalidate(&mut self) {
        self.cursor = None;
    }

    pub(crate) fn apply_image_records(
        &mut self,
        update: Update,
        records: Vec<crate::images::Record>,
    ) -> Result<SyncOutcome> {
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
                let mut images = std::collections::BTreeMap::new();
                let mut remaining = crate::images::MAX_BYTES;
                for record in records {
                    let index = record
                        .sequence
                        .checked_sub(previous.unwrap().sequence + 1)
                        .and_then(|index| usize::try_from(index).ok())
                        .ok_or_else(|| Error::Invalid("image output sequence mismatch".into()))?;
                    let Some(Delta::OutputWithImages(bytes)) = events.get(index) else {
                        return Err(Error::Invalid(
                            "image resource has no matching output".into(),
                        ));
                    };
                    if record.transfers.is_empty() || images.contains_key(&index) {
                        return Err(Error::Invalid("duplicate image output sequence".into()));
                    }
                    let transfers = record
                        .transfers
                        .into_iter()
                        .map(|transfer| {
                            let encoded = self.image_cache.get(&transfer.id).ok_or_else(|| {
                                Error::Invalid("missing acquired image resource".into())
                            })?;
                            // Repeated references occupy the cache once, but each
                            // materialized transfer owns a separate pixel buffer.
                            remaining = remaining.checked_sub(encoded.len()).ok_or_else(|| {
                                Error::Invalid("image replay budget exceeded".into())
                            })?;
                            let image = postcard::from_bytes(encoded)
                                .map_err(|error| Error::Invalid(error.to_string()))?;
                            Ok(terminal_engine::ImageTransfer {
                                offset: transfer.offset,
                                image,
                            })
                        })
                        .collect::<Result<Vec<_>>>()?;
                    terminal_engine::ImageTransfer::validate_all(bytes, &transfers)?;
                    images.insert(index, transfers);
                }
                for (index, event) in events.into_iter().enumerate() {
                    match event {
                        Delta::Output(data) => {
                            session.feed(&data)?;
                        }
                        Delta::OutputWithImages(data) => {
                            let transfers = images
                                .remove(&index)
                                .ok_or_else(|| Error::Invalid("missing image batch".into()))?;
                            session.feed_with_images(&data, &transfers)?;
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

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn shared_memory_images_follow_sync_watch_and_binary_cache() {
        use crate::{Access, Host, Launch, Network, SecretKey, Server};
        use base64::Engine;
        use std::{io::Write, process::Command, time::Duration};
        use terminal_engine::ImagePolicy;

        tokio::time::timeout(Duration::from_secs(10), async {
            let mut object = tempfile::Builder::new()
                .prefix("terminal-engine-remote-")
                .tempfile_in("/dev/shm")
                .unwrap();
            let path = object.path().to_owned();
            let name = format!("/{}", path.file_name().unwrap().to_str().unwrap());
            object.write_all(&[23, 89, 144, 255]).unwrap();
            let payload = base64::engine::general_purpose::STANDARD.encode(name.as_bytes());
            let mut command = Command::new("/bin/sh");
            command.arg("-c").arg(format!(
                "read first; printf '\\033_Ga=T,t=s,f=32,s=1,v=1,i=71,S=4,q=2;{payload}\\033\\\\'; \
                 read second; printf '\\033_Ga=d,d=I,i=71,q=2\\033\\\\'; read done"
            ));
            let host = Host::new(vec![Launch {
                command,
                options: SessionOptions::default()
                    .with_image_policy(ImagePolicy::default().with_shared_memory_access(true)),
                history: None,
            }])
            .unwrap();
            let key = SecretKey::generate();
            let server = Server::bind(
                Network::direct(SecretKey::generate()),
                host,
                [(key.public(), Access::ALL)].into(),
                None,
            )
            .await
            .unwrap();
            let client = Client::connect(Network::direct(key), server.addr())
                .await
                .unwrap();
            let Response::Sessions(sessions) = client.call(Request::List).await.unwrap() else {
                panic!("expected session list");
            };
            client
                .call(Request::Attach {
                    session: sessions[0],
                })
                .await
                .unwrap();
            client.call(Request::Claim).await.unwrap();
            let mut replica = Replica::new();
            assert_eq!(replica.sync(&client).await.unwrap(), SyncOutcome::Full);
            client
                .call(Request::Input {
                    id: crate::Uuid::new_v4(),
                    bytes: b"first\n".to_vec(),
                })
                .await
                .unwrap();
            loop {
                replica.watch(&client).await.unwrap();
                if replica
                    .session()
                    .unwrap()
                    .with_image(71, |image| {
                        assert_eq!(image.pixels, &[23, 89, 144, 255]);
                    })
                    .is_ok()
                {
                    break;
                }
            }
            assert!(
                !path.exists(),
                "the host must unlink the acquired shared-memory object"
            );
            assert_eq!(replica.image_cache.ids().len(), 1);
            let first_session = replica.session().unwrap().id();
            assert_eq!(replica.sync(&client).await.unwrap(), SyncOutcome::Unchanged);
            assert_eq!(replica.session().unwrap().id(), first_session);

            let mut bootstrap = Replica::new();
            assert_eq!(bootstrap.sync(&client).await.unwrap(), SyncOutcome::Full);
            assert_eq!(
                bootstrap
                    .session()
                    .unwrap()
                    .with_image(71, |image| image.pixels.to_vec())
                    .unwrap(),
                [23, 89, 144, 255]
            );
            client
                .call(Request::Input {
                    id: crate::Uuid::new_v4(),
                    bytes: b"second\n".to_vec(),
                })
                .await
                .unwrap();
            loop {
                replica.watch(&client).await.unwrap();
                if replica.session().unwrap().with_image(71, |_| ()).is_err() {
                    break;
                }
            }
            assert_eq!(replica.session().unwrap().id(), first_session);
            client.close().await;
            server.shutdown().await;
        })
        .await
        .unwrap();
    }
}
