use super::*;
use crate::remote::failed;
use std::cell::Cell;
use terminal_engine_remote::target::{LeaseState, TargetClient};
use tokio::sync::{MutexGuard, watch};

/// Read waits do not lock replica state or writer lease operations.
pub(super) struct TargetState {
    identity: Arc<()>,
    native: Mutex<Option<TargetClient>>,
    replica: SharedReplica,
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
            replica: SharedReplica::new(Some(session)),
            client,
            host,
            session,
            closed,
            read_uncertain: Cell::new(false),
        }
    }
    #[cfg(test)]
    pub(super) fn on_wait(&self, started: std::sync::mpsc::SyncSender<()>) {
        *self.replica.waiting.borrow_mut() = Some(started);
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
    pub(super) fn diagnostics(&self) -> Result<serde_json::Value> {
        self.check_open()?;
        // Never wait behind a pending writer just to inspect it.
        let native = self.native.try_lock().ok();
        let evidence = native
            .as_ref()
            .and_then(|guard| guard.as_ref())
            .map(|native| {
                let snapshot = native.diagnostics();
                serde_json::json!({
                    "kind": snapshot.kind,
                    "closed": snapshot.closed,
                    "lease": snapshot.lease,
                    "uncertain_input": snapshot.uncertain_input,
                })
            });
        Ok(serde_json::json!({
            "scope": "device_target",
            "native_operation_active": native.is_none(),
            "target": evidence,
            "read_uncertain": self.read_uncertain.get(),
            "replica": self.replica.diagnostics()?,
        }))
    }

    async fn synchronize(&self, timeout: Option<Duration>) -> Result<RemoteObservation> {
        let mut closed = self.closed.subscribe();
        self.check_open()?;
        let synchronize = self.replica.synchronize(timeout.is_some(), |request| {
            self.client.remote(self.host, Some(self.session), request)
        });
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

    async fn semantic(
        &self,
        since: Option<terminal_engine_remote::SemanticCursor>,
        timeout: Option<Duration>,
    ) -> Result<crate::RemoteSemanticUpdate> {
        let mut closed = self.closed.subscribe();
        self.check_open()?;
        let call = async {
            match self
                .client
                .remote(
                    self.host,
                    Some(self.session),
                    terminal_engine_remote::Request::SemanticWatch { since },
                )
                .await
                .map_err(remote)?
            {
                terminal_engine_remote::Response::SemanticUpdate(update) => Ok(update.into()),
                response => Err(crate::remote::unexpected(response)),
            }
        };
        let read = async {
            match timeout {
                Some(timeout) => tokio::time::timeout(timeout, call)
                    .await
                    .map_err(|_| RemoteError::TimedOut)?,
                None => call.await,
            }
        };
        tokio::select! {
            biased;
            _ = closed.changed() => Err(RemoteError::Closed),
            result = read => result,
        }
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
    /// Privacy-safe local evidence. No remote resource or route measurement is implied.
    /// `target` contains native lease/delivery evidence; `replica` describes the local copy.
    /// `read_uncertain` can make a held native lease uncertain in this binding.
    pub fn diagnostics_json(&self) -> Result<String> {
        self.run(
            |target| async move { serde_json::to_string(&target.diagnostics()?).map_err(failed) },
        )
    }

    /// Read host semantic evidence without acquiring input ownership.
    /// The host and approved application must both grant history access.
    pub fn semantic_snapshot(&self) -> Result<crate::RemoteSemanticUpdate> {
        self.run(|target| async move { target.semantic(None, None).await })
    }

    /// Resume one host semantic page without polling. Preserve the cursor on failure.
    /// Target closure cancels this read without closing other targets.
    pub fn semantic_watch(
        &self,
        since: crate::RemoteSemanticCursor,
        timeout_ms: u32,
    ) -> Result<crate::RemoteSemanticUpdate> {
        if timeout_ms == 0 {
            return Err(invalid("semantic watch timeout must be greater than zero"));
        }
        let since = since.native()?;
        self.run(move |target| async move {
            target
                .semantic(
                    Some(since),
                    Some(Duration::from_millis(u64::from(timeout_ms))),
                )
                .await
        })
    }

    /// Freeze an immutable export without claiming input. The existing history grant applies.
    /// Recording export seals opted-in capture; native payloads require a trusted source.
    pub fn export_artifact(
        &self,
        kind: crate::ArtifactKind,
    ) -> Result<Arc<crate::ArtifactManifest>> {
        self.run(move |target| async move {
            let mut native = target.native().await?;
            let native = native
                .as_mut()
                .ok_or(RemoteError::Closed)?
                .artifact_export(kind)
                .await
                .map_err(remote)?;
            Ok(Arc::new(crate::ArtifactManifest { native }))
        })
    }

    /// Fetch one verified immutable range for this target's session.
    pub fn artifact_range(
        &self,
        manifest: Arc<crate::ArtifactManifest>,
        offset: u64,
    ) -> Result<Vec<u8>> {
        self.run(move |target| async move {
            let mut native = target.native().await?;
            Ok(native
                .as_mut()
                .ok_or(RemoteError::Closed)?
                .artifact_range(&manifest.native, offset)
                .await
                .map_err(remote)?
                .bytes)
        })
    }

    /// Sensitive history under the existing host grant. This never claims a writer.
    pub fn history_json(&self, after: Option<u64>, limit: u32) -> Result<String> {
        self.run(move |target| async move {
            let mut native = target.native().await?;
            let history = native
                .as_mut()
                .ok_or(RemoteError::Closed)?
                .history(after, limit)
                .await
                .map_err(remote)?;
            serde_json::to_string(&history).map_err(failed)
        })
    }

    /// Sensitive native checkpoint from the trusted host, subject to its existing grant.
    pub fn checkpoint(&self) -> Result<Vec<u8>> {
        self.run(|target| async move {
            let mut native = target.native().await?;
            native
                .as_mut()
                .ok_or(RemoteError::Closed)?
                .checkpoint()
                .await
                .map_err(remote)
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
    /// Repeated shutdown is safe and cannot release a newer binding's writer lease.
    pub fn shutdown(&self) -> Result<()> {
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
            target.replica.reset(Some(session));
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

#[cfg(test)]
mod diagnostic_tests {
    use super::*;

    #[test]
    fn pending_native_operation_does_not_block_diagnostics_or_fabricate_lease() {
        let key = DeviceAppKey::generate();
        let host = key.id();
        let source = terminal_engine::Session::replay(Default::default()).unwrap();
        let client = DeviceClient::connect(
            DeviceEndpoint {
                endpoint_id: host.clone(),
                address: "127.0.0.1:1".into(),
            },
            key,
        )
        .unwrap();
        let target = client
            .target(DeviceSession {
                host_id: host,
                session_id: source.id().to_string(),
            })
            .unwrap();
        target
            .run(|target| async move {
                let _pending = target.native().await?;
                let snapshot = target.diagnostics()?;
                assert_eq!(snapshot["native_operation_active"], true);
                assert!(snapshot["target"].is_null());
                assert_eq!(snapshot["replica"]["initialized"], false);
                Ok(())
            })
            .unwrap();
        let snapshot: serde_json::Value =
            serde_json::from_str(&target.diagnostics_json().unwrap()).unwrap();
        assert_eq!(snapshot["native_operation_active"], false);
        assert_eq!(snapshot["target"]["lease"], "unclaimed");
        client.shutdown().unwrap();
    }
}
