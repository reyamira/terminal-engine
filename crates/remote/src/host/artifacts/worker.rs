use super::*;
use tokio::sync::mpsc;

const QUEUE_CAPACITY: usize = 4;

#[derive(Default)]
pub(in crate::host) struct Worker {
    sender: Option<mpsc::Sender<Job>>,
}

pub(in crate::host) struct Pending(mpsc::OwnedPermit<Job>);

pub(in crate::host) enum Capture {
    Checkpoint(Vec<u8>),
    Recording(Recording),
}

enum Job {
    Export {
        session: SessionId,
        kind: Kind,
        capture: Option<Capture>,
        reply: oneshot::Sender<Result<Response>>,
    },
    Range {
        session: SessionId,
        id: Id,
        offset: u64,
        reply: oneshot::Sender<Result<Response>>,
        recording_allowed: bool,
    },
    #[cfg(test)]
    Pause {
        entered: std::sync::mpsc::SyncSender<()>,
        release: std::sync::mpsc::Receiver<()>,
    },
}

impl Worker {
    fn start() -> Result<mpsc::Sender<Job>> {
        let (sender, mut receive) = mpsc::channel(QUEUE_CAPACITY);
        std::thread::Builder::new()
            .name("terminal-remote-artifacts".into())
            .spawn(move || {
                let mut store = Store::default();
                let mut recordings = HashMap::new();
                while let Some(job) = receive.blocking_recv() {
                    match job {
                        Job::Export {
                            session,
                            kind,
                            capture,
                            reply,
                        } => {
                            if reply.is_closed() {
                                // A stopped recording must survive a cancelled first export.
                                if let Some(Capture::Recording(recording)) = capture {
                                    recordings.insert(session, RecordingExport::Pending(recording));
                                }
                                continue;
                            }
                            let result =
                                export(&mut store, &mut recordings, session, kind, capture);
                            let _ = reply.send(result.map(Response::Export));
                        }
                        Job::Range {
                            session,
                            id,
                            offset,
                            reply,
                            recording_allowed,
                        } => {
                            if !reply.is_closed() {
                                let result = store.exports.get(&(session, id))
                                    .ok_or_else(|| invalid("artifact expired or is not in this session"))
                                    .and_then(|export| {
                                        if export.manifest.kind == Kind::Recording && !recording_allowed {
                                            Err(invalid("recording export requires the session owner's permission"))
                                        } else {
                                            Ok(())
                                        }
                                    })
                                    .and_then(|()| store.range(session, id, offset));
                                let _ = reply.send(result.map(Response::Artifact));
                            }
                        }
                        #[cfg(test)]
                        Job::Pause { entered, release } => {
                            let _ = entered.send(());
                            let _ = release.recv();
                        }
                    }
                }
                // Dropping the private store closes every anonymous artifact file.
            })?;
        Ok(sender)
    }

    // Hosts that never export need no additional thread or queue.
    pub(in crate::host) fn reserve(&mut self) -> Result<Pending> {
        let sender = match &self.sender {
            Some(sender) => sender,
            None => self.sender.insert(Self::start()?),
        };
        Self::permit(sender)
    }

    fn permit(sender: &mpsc::Sender<Job>) -> Result<Pending> {
        sender
            .clone()
            .try_reserve_owned()
            .map(Pending)
            .map_err(|error| match error {
                mpsc::error::TrySendError::Full(_) => Error::Busy,
                mpsc::error::TrySendError::Closed(_) => {
                    Error::Disconnected("artifact worker stopped".into())
                }
            })
    }

    pub(in crate::host) fn range(
        &self,
        session: SessionId,
        id: Id,
        offset: u64,
        recording_allowed: bool,
    ) -> Result<oneshot::Receiver<Result<Response>>> {
        let sender = self
            .sender
            .as_ref()
            .ok_or_else(|| invalid("artifact expired or is not in this session"))?;
        let pending = Self::permit(sender)?;
        let (reply, receive) = oneshot::channel();
        pending.0.send(Job::Range {
            session,
            id,
            offset,
            reply,
            recording_allowed,
        });
        Ok(receive)
    }

    #[cfg(test)]
    pub(in crate::host) fn pause(&mut self) -> std::sync::mpsc::SyncSender<()> {
        let (entered, receive) = std::sync::mpsc::sync_channel(0);
        let (release, wait) = std::sync::mpsc::sync_channel(0);
        self.reserve().unwrap().0.send(Job::Pause {
            entered,
            release: wait,
        });
        receive.recv().unwrap();
        release
    }
}

impl Pending {
    pub(in crate::host) fn export(
        self,
        session: SessionId,
        kind: Kind,
        capture: Option<Capture>,
    ) -> oneshot::Receiver<Result<Response>> {
        let (reply, receive) = oneshot::channel();
        self.0.send(Job::Export {
            session,
            kind,
            capture,
            reply,
        });
        receive
    }
}

fn export(
    store: &mut Store,
    recordings: &mut HashMap<SessionId, RecordingExport>,
    session: SessionId,
    kind: Kind,
    capture: Option<Capture>,
) -> Result<Manifest> {
    match capture {
        Some(Capture::Checkpoint(bytes)) => store.insert(session, kind, |writer| {
            writer.write_all(&bytes)?;
            Ok(())
        }),
        capture => {
            if let Some(Capture::Recording(recording)) = capture {
                recordings.insert(session, RecordingExport::Pending(recording));
            }
            let manifest = match recordings
                .get(&session)
                .expect("recording captured before export")
            {
                RecordingExport::Sealed(id) => return store.manifest(session, *id),
                RecordingExport::Pending(recording) => store.insert(session, kind, |writer| {
                    serde_json::to_writer(writer, recording).map_err(remote)
                })?,
            };
            recordings.insert(session, RecordingExport::Sealed(manifest.id));
            Ok(manifest)
        }
    }
}
