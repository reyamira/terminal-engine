use super::*;
use crate::remote::failed;
use std::cell::Cell;
use terminal_engine_remote::device::target::{LeaseState, TargetClient};
use tokio::sync::{MutexGuard, watch};

/// Read waits own only the replica lock. They never lock writer lease operations.
pub(super) struct TargetState {
    identity: Arc<()>,
    native: Mutex<Option<TargetClient>>,
    replica: Mutex<Option<Replica>>,
    client: Arc<NativeClient>,
    host: EndpointId,
    session: SessionId,
    closed: watch::Sender<bool>,
    read_uncertain: Cell<bool>,
}
impl TargetState {
    fn new(client: Arc<NativeClient>, host: EndpointId, session: SessionId) -> Self {
        let (closed, _) = watch::channel(false);
        Self {
            identity: Arc::new(()),
            native: Mutex::new(Some(TargetClient::new(client.clone(), host, session))),
            replica: Mutex::new(Some(Replica::new())),
            client,
            host,
            session,
            closed,
            read_uncertain: Cell::new(false),
        }
    }
    fn check_open(&self) -> Result<()> {
        if *self.closed.borrow() {
            Err(RemoteError::Closed)
        } else {
            Ok(())
        }
    }
    async fn native(&self) -> Result<MutexGuard<'_, Option<TargetClient>>> {
        self.check_open()?;
        let guard = self.native.lock().await;
        self.check_open()?;
        Ok(guard)
    }
    fn check_write(&self) -> Result<()> {
        if self.read_uncertain.get() {
            Err(failed(
                "writer lease is uncertain; explicitly claim or release before input",
            ))
        } else {
            Ok(())
        }
    }
    async fn synchronize(&self, timeout: Option<Duration>) -> Result<RemoteObservation> {
        let mut closed = self.closed.subscribe();
        self.check_open()?;
        let synchronize = async {
            let mut guard = self.replica.lock().await;
            self.check_open()?;
            let replica = guard.as_mut().ok_or(RemoteError::Closed)?;
            if timeout.is_some() {
                self.client
                    .watch(self.host, self.session, replica)
                    .await
                    .map_err(remote)?;
            } else {
                self.client
                    .sync(self.host, self.session, replica)
                    .await
                    .map_err(remote)?;
            }
            replica_observation(replica)
        };
        let read = async {
            match timeout {
                Some(deadline) => tokio::time::timeout(deadline, synchronize)
                    .await
                    .map_err(|_| RemoteError::TimedOut)?,
                None => synchronize.await,
            }
        };
        let result = tokio::select! {
            biased;
            _ = closed.changed() => Err(RemoteError::Closed),
            result = read => result,
        };
        if result.is_err() {
            self.read_uncertain.set(true);
        }
        result
    }
}

#[derive(uniffi::Enum)]
pub enum DeviceLeaseState {
    Unclaimed,
    Held,
    Uncertain,
}

/// Handles for one open host/session binding share lease evidence and a replica.
/// A closed binding cannot resolve a new binding created for the same session.
/// Do not mix raw DeviceClient lease calls with target lease control.
#[derive(uniffi::Object)]
pub struct DeviceTarget {
    owner: Arc<Owner<State>>,
    host: EndpointId,
    session: SessionId,
    identity: Arc<()>,
}

#[uniffi::export]
impl DeviceClient {
    /// Bind locally without network work or acquiring a writer lease.
    /// After close completes, a fresh call creates a new binding and replica.
    pub fn target(&self, session: DeviceSession) -> Result<Arc<DeviceTarget>> {
        let (host, session) = session.native()?;
        let identity = self.owner.run(move |state| async move {
            let mut targets = state.targets.borrow_mut();
            let target = targets
                .entry((host, session))
                .or_insert_with(|| Rc::new(TargetState::new(state.client.clone(), host, session)));
            target.check_open()?;
            Ok(target.identity.clone())
        })?;
        Ok(Arc::new(DeviceTarget {
            owner: self.owner.clone(),
            host,
            session,
            identity,
        }))
    }
    /// Sensitive host history JSON, available only through the app's existing grant.
    pub fn history_json(
        &self,
        session: DeviceSession,
        after: Option<u64>,
        limit: u32,
    ) -> Result<String> {
        let (host, session) = session.native()?;
        self.owner.run(move |state| async move {
            match state
                .client
                .remote(
                    host,
                    Some(session),
                    terminal_engine_remote::Request::History { after, limit },
                )
                .await
                .map_err(remote)?
            {
                terminal_engine_remote::Response::History(history) => {
                    serde_json::to_string(&history).map_err(failed)
                }
                response => Err(crate::remote::unexpected(response)),
            }
        })
    }
    /// Sensitive native checkpoint, not a portable document or safe untrusted import.
    pub fn checkpoint(&self, session: DeviceSession) -> Result<Vec<u8>> {
        let (host, session) = session.native()?;
        self.owner.run(move |state| async move {
            match state
                .client
                .remote(
                    host,
                    Some(session),
                    terminal_engine_remote::Request::Checkpoint,
                )
                .await
                .map_err(remote)?
            {
                terminal_engine_remote::Response::Checkpoint(bytes) => Ok(bytes),
                response => Err(crate::remote::unexpected(response)),
            }
        })
    }
}

#[uniffi::export]
impl DeviceTarget {
    pub fn session(&self) -> DeviceSession {
        DeviceSession {
            host_id: self.host.to_string(),
            session_id: self.session.to_string(),
        }
    }
    /// Evidence only. Held does not promise that the host's lease is still live.
    pub fn lease(&self) -> Result<DeviceLeaseState> {
        self.run(|target| async move {
            let mut native = target.native().await?;
            let lease = native.as_mut().ok_or(RemoteError::Closed)?.lease();
            Ok(match lease {
                LeaseState::Unclaimed => DeviceLeaseState::Unclaimed,
                LeaseState::Held if !target.read_uncertain.get() => DeviceLeaseState::Held,
                _ => DeviceLeaseState::Uncertain,
            })
        })
    }
    pub fn sync(&self) -> Result<RemoteObservation> {
        self.run(|target| async move { target.synchronize(None).await })
    }
    /// Event-driven wait. Input, release and close can run during an idle watch.
    /// Timeout cancels the watch; explicitly reclaim an uncertain writer before input.
    pub fn watch(&self, timeout_ms: u32) -> Result<RemoteObservation> {
        if timeout_ms == 0 {
            return Err(invalid("watch timeout must be greater than zero"));
        }
        self.run(move |target| async move {
            target
                .synchronize(Some(Duration::from_millis(u64::from(timeout_ms))))
                .await
        })
    }
    pub fn claim(&self) -> Result<()> {
        self.run(|target| async move {
            let mut native = target.native().await?;
            native
                .as_mut()
                .ok_or(RemoteError::Closed)?
                .claim()
                .await
                .map_err(remote)?;
            target.read_uncertain.set(false);
            Ok(())
        })
    }
    pub fn release(&self) -> Result<()> {
        self.run(|target| async move {
            let mut native = target.native().await?;
            native
                .as_mut()
                .ok_or(RemoteError::Closed)?
                .release()
                .await
                .map_err(remote)?;
            target.read_uncertain.set(false);
            Ok(())
        })
    }
    /// Submit once with a fresh UUID. After uncertainty, query receipt, never replay.
    pub fn input(&self, input_id: String, bytes: Vec<u8>) -> Result<RemoteInputStatus> {
        let id = input_id.parse().map_err(invalid)?;
        self.run(move |target| async move {
            let mut native = target.native().await?;
            target.check_write()?;
            Ok(input_status(
                native
                    .as_mut()
                    .ok_or(RemoteError::Closed)?
                    .input(id, bytes)
                    .await
                    .map_err(remote)?,
            ))
        })
    }
    pub fn key(&self, input_id: String, event: KeyInput) -> Result<RemoteInputStatus> {
        let id = input_id.parse().map_err(invalid)?;
        let event = event.native().map_err(invalid)?;
        self.run(move |target| async move {
            let mut native = target.native().await?;
            target.check_write()?;
            Ok(input_status(
                native
                    .as_mut()
                    .ok_or(RemoteError::Closed)?
                    .key(id, event)
                    .await
                    .map_err(remote)?,
            ))
        })
    }
    pub fn receipt(&self, input_id: String) -> Result<RemoteInputStatus> {
        let id = input_id.parse().map_err(invalid)?;
        self.run(move |target| async move {
            let mut native = target.native().await?;
            Ok(input_status(
                native
                    .as_mut()
                    .ok_or(RemoteError::Closed)?
                    .receipt(id)
                    .await
                    .map_err(remote)?,
            ))
        })
    }
    pub fn resize(&self, columns: u32, rows: u32) -> Result<()> {
        self.run(move |target| async move {
            let mut native = target.native().await?;
            target.check_write()?;
            native
                .as_mut()
                .ok_or(RemoteError::Closed)?
                .resize(columns, rows)
                .await
                .map_err(remote)
        })
    }
    /// Cancel watches, release the lease, and drop native replica state.
    /// All handles for this binding become closed, including when release fails.
    /// Repeated close is safe and cannot release a newer binding's writer lease.
    pub fn close(&self) -> Result<()> {
        let (host, session, identity) = (self.host, self.session, self.identity.clone());
        self.owner.run(move |state| async move {
            let target = state
                .targets
                .borrow()
                .get(&(host, session))
                .filter(|target| Arc::ptr_eq(&target.identity, &identity))
                .cloned();
            let Some(target) = target else {
                return Ok(());
            };
            target.closed.send_replace(true);
            // Cancelled reads release the replica lock before this drop completes.
            target.replica.lock().await.take();
            let mut native = target.native.lock().await;
            let result = match native.as_mut() {
                Some(native) => native.close().await.map_err(remote),
                None => Ok(()),
            };
            native.take();
            let mut targets = state.targets.borrow_mut();
            if targets
                .get(&(host, session))
                .is_some_and(|current| Arc::ptr_eq(&current.identity, &identity))
            {
                targets.remove(&(host, session));
            }
            result
        })
    }
}
impl DeviceTarget {
    fn run<T, F, Fut>(&self, operation: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(Rc<TargetState>) -> Fut + Send + 'static,
        Fut: Future<Output = Result<T>> + 'static,
    {
        let (host, session, identity) = (self.host, self.session, self.identity.clone());
        self.owner.run(move |state| async move {
            let target = state
                .targets
                .borrow()
                .get(&(host, session))
                .filter(|target| Arc::ptr_eq(&target.identity, &identity))
                .cloned()
                .ok_or(RemoteError::Closed)?;
            target.check_open()?;
            operation(target).await
        })
    }
}
