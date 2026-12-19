use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};

use super::{TargetClient, TargetControl};
#[cfg(feature = "device")]
use crate::device::DeviceClient;
use crate::{
    Access, Client, EndpointAddr, EndpointId, Host, Network, Request, Response, Result, SecretKey,
    SessionId, Uuid,
    validation::{Expected, unexpected},
};

/// The caller-facing transport, independent of the PTY's physical location.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetKind {
    Local,
    Remote,
    Device,
}

/// A session source. Attaching consumes this handle so another caller cannot
/// redirect input by changing the selected session on the same connection.
///
/// ```no_run
/// use std::sync::Arc;
/// use terminal_engine_remote::{Access, Host, Result, SessionId, target::Target};
///
/// async fn inspect(host: Arc<Host>, id: SessionId) -> Result<()> {
///     let mut terminal = Target::local(host, Access::READ_ONLY).attach(id).await?;
///     while !terminal.replica().is_complete() {
///         terminal.watch().await?;
///     }
///     terminal.close().await
/// }
/// ```
pub struct Target(Backend);

enum Backend {
    Local(Local),
    Remote {
        client: Client,
        host: EndpointId,
        generation: AtomicU64,
    },
    #[cfg(feature = "device")]
    Device {
        client: Arc<DeviceClient>,
        host: EndpointId,
    },
}

struct Local {
    host: Arc<Host>,
    access: Access,
    peer: EndpointId,
    connection: Mutex<Option<Uuid>>,
}

impl Drop for Local {
    fn drop(&mut self) {
        if let Some(id) = self.connection.get_mut().unwrap().take() {
            // Use the same lossless cleanup lane as a dropped network connection.
            drop(self.host.queue_disconnect(id));
        }
    }
}

impl Target {
    /// For the trusted owner of an embedded or standalone host. Access limits
    /// this handle, not the holder of the original `Arc<Host>`. As on a
    /// standalone server, live views include scrollback. Do not pass to guests.
    pub fn local(host: Arc<Host>, access: Access) -> Self {
        Self::local_as(host, access, &SecretKey::generate())
    }

    /// Reuse the same local application identity to query receipts after reattachment.
    /// The host, not this function, decides whether to trust the caller and its key.
    pub fn local_as(host: Arc<Host>, access: Access, key: &SecretKey) -> Self {
        Self(Backend::Local(Local {
            host,
            access,
            peer: key.public(),
            connection: Mutex::new(None),
        }))
    }

    /// Open a private ordered QUIC connection. No other client can switch it.
    pub async fn remote(network: Network, addr: EndpointAddr) -> Result<Self> {
        let host = addr.id;
        let client = Client::connect(network, addr).await?;
        Ok(Self(Backend::Remote {
            generation: AtomicU64::new(client.generation()),
            client,
            host,
        }))
    }

    /// Address a device, including any explicitly published supervisor sessions.
    #[cfg(feature = "device")]
    pub fn device(client: Arc<DeviceClient>, host: EndpointId) -> Self {
        Self(Backend::Device { client, host })
    }

    pub fn kind(&self) -> TargetKind {
        match self.0 {
            Backend::Local(_) => TargetKind::Local,
            Backend::Remote { .. } => TargetKind::Remote,
            #[cfg(feature = "device")]
            Backend::Device { .. } => TargetKind::Device,
        }
    }

    pub fn host(&self) -> Option<EndpointId> {
        match self.0 {
            Backend::Local(_) => None,
            Backend::Remote { host, .. } => Some(host),
            #[cfg(feature = "device")]
            Backend::Device { host, .. } => Some(host),
        }
    }

    pub async fn sessions(&self) -> Result<Vec<SessionId>> {
        match &self.0 {
            Backend::Local(local) => local.host.sessions(local.peer).await,
            Backend::Remote { client, .. } => match client.call(Request::List).await? {
                Response::Sessions(ids) => Ok(ids),
                _ => Err(unexpected()),
            },
            #[cfg(feature = "device")]
            Backend::Device { client, host } => client.sessions(*host).await,
        }
    }

    /// Select a session and verify the attachment without taking input control.
    pub async fn attach(self, session: SessionId) -> Result<TargetClient> {
        let control = self.attach_control(session).await?;
        let mut handle = TargetClient::from_control(control);
        handle.sync().await?;
        Ok(handle)
    }

    /// Verify a fixed, read-only attachment without constructing a terminal replica.
    pub async fn attach_control(self, session: SessionId) -> Result<TargetControl> {
        if let Backend::Local(local) = &self.0 {
            *local.connection.lock().unwrap() = Some(Uuid::new_v4());
        }
        match self.call(session, Request::Attach { session }).await? {
            Response::Attached(attached) if attached == session => {}
            _ => return Err(unexpected()),
        }
        self.reconnected();
        Ok(TargetControl::bound(self, session))
    }

    pub(super) async fn call(&self, session: SessionId, request: Request) -> Result<Response> {
        let session = Some(session);
        match &self.0 {
            Backend::Local(local) => {
                let expected = Expected::new(session, &request)?;
                let safe = request.is_safe_read();
                let connection = local
                    .connection
                    .lock()
                    .unwrap()
                    .ok_or_else(|| crate::Error::Disconnected("local target closed".into()))?;
                let response = local
                    .host
                    .call(connection, local.peer, local.access, request)
                    .await?;
                expected.validate_call(session, response, safe)
            }
            Backend::Remote { client, .. } => client.call(request).await,
            #[cfg(feature = "device")]
            Backend::Device { client, host } => client.remote(*host, session, request).await,
        }
    }

    pub(super) async fn images(
        &self,
        session: SessionId,
        plan: crate::images::Plan,
        cache: &mut crate::images::Cache,
    ) -> Result<Vec<crate::images::Record>> {
        if plan.since.session != session || plan.next.session != session {
            return Err(crate::Error::Invalid("image plan session mismatch".into()));
        }
        match &self.0 {
            Backend::Local(local) => {
                let connection = local
                    .connection
                    .lock()
                    .unwrap()
                    .ok_or_else(|| crate::Error::Disconnected("local target closed".into()))?;
                let batch = local
                    .host
                    .images(connection, local.peer, local.access, plan)
                    .await?;
                cache.insert_batch(&batch)?;
                Ok(batch.records)
            }
            Backend::Remote { client, .. } => {
                if !client
                    .negotiated_protocol()
                    .await?
                    .capabilities
                    .supports(crate::images::OPERATION)
                {
                    return Ok(Vec::new());
                }
                client.images(plan, cache).await
            }
            #[cfg(feature = "device")]
            Backend::Device { client, host } => client.images(*host, session, plan, cache).await,
        }
    }

    /// Only the direct client owns its endpoint. A broker manages its own routes.
    pub(super) fn direct_client(&self) -> Option<&Client> {
        match &self.0 {
            Backend::Remote { client, .. } => Some(client),
            _ => None,
        }
    }

    pub(super) fn has_reconnected(&self) -> bool {
        match &self.0 {
            Backend::Remote {
                client, generation, ..
            } => client.generation() != generation.load(Ordering::SeqCst),
            _ => false,
        }
    }

    pub(super) fn reconnected(&self) -> bool {
        if let Backend::Remote {
            client, generation, ..
        } = &self.0
        {
            let current = client.generation();
            return generation.swap(current, Ordering::SeqCst) != current;
        }
        false
    }

    pub(super) async fn disconnect(&self) {
        match &self.0 {
            Backend::Local(local) => {
                let connection = local.connection.lock().unwrap().take();
                if let Some(id) = connection {
                    local.host.disconnect(id).await;
                }
            }
            Backend::Remote { client, .. } => client.close().await,
            #[cfg(feature = "device")]
            Backend::Device { .. } => unreachable!("device clients share an endpoint"),
        }
    }
}
