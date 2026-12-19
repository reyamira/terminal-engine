//! A publisher initiates one authenticated loopback connection. The daemon opens
//! terminal streams back on that connection, never to an address supplied by an app.
use super::{DeviceClient, runtime::Runtime};
use crate::{
    Access, Cursor, EndpointId, Error, Host, Request, Result, SessionId, Uuid,
    network::{self, Wire},
    server::{self, Provider},
};
use futures_util::{StreamExt, stream::FuturesUnordered};
use iroh::endpoint::Connection;
use serde::{Deserialize, Serialize};
use std::{sync::Arc, time::Duration};
use tokio::{sync::watch, time::timeout};
use tokio_util::sync::CancellationToken;

pub(crate) const MAX_SESSIONS: usize = 256;
const DEADLINE: Duration = Duration::from_secs(10);

#[derive(Serialize, Deserialize)]
pub(crate) enum Open {
    Attach {
        session: SessionId,
        peer: EndpointId,
        access: Access,
    },
    Watch {
        attachment: Uuid,
        since: Cursor,
        visible: bool,
    },
    SemanticWatch {
        attachment: Uuid,
        since: Option<crate::SemanticCursor>,
    },
    CollaborationWatch {
        attachment: Uuid,
        since: Option<crate::collaboration::Cursor>,
    },
    AttachControlled {
        session: SessionId,
        peer: EndpointId,
        access: Access,
        expires: Option<u64>,
    },
    Images {
        attachment: Uuid,
        plan: crate::images::Plan,
    },
}

impl Runtime {
    pub(super) async fn register(
        &self,
        conn: &Connection,
        sessions: Vec<SessionId>,
    ) -> Result<(Arc<Provider>, watch::Receiver<()>)> {
        let peer = conn.remote_id();
        // Never wait for the PTY owner while holding the revocation lock.
        let grant = self.registry.publisher_grant(peer)?;
        if sessions.is_empty()
            || sessions.len() > MAX_SESSIONS
            || sessions.iter().any(|id| !grant.allows(*id))
        {
            return Err(Error::Denied);
        }
        let membership = self.server.membership();
        let local = timeout(DEADLINE, self.server.sessions())
            .await
            .map_err(|_| Error::Busy)??;
        let _guard = self.updates.lock().await;
        let grant = self.registry.publisher_grant(peer)?;
        if membership.has_changed().unwrap_or(true)
            || sessions
                .iter()
                .any(|id| local.contains(id) || !grant.allows(*id))
        {
            return Err(Error::Denied);
        }
        let provider = self
            .server
            .register_provider(conn.clone(), sessions, grant)?;
        Ok((provider, membership))
    }
}

/// A fixed set of sessions published by one application. Dropping this handle
/// withdraws the set. `shutdown` also waits for local writer leases to be released.
/// Losing the daemon or changing the host's shared membership ends the publication;
/// a new selection always requires an explicit call to [`DeviceClient::publish`].
pub struct Publication {
    conn: Connection,
    stopped: CancellationToken,
    config: crate::ServerConfig,
}

impl Publication {
    /// Effective local publisher stream and reply policy.
    pub fn config(&self) -> &crate::ServerConfig {
        &self.config
    }

    /// Wait until registration ended and the host processed its disconnects.
    pub async fn stopped(&self) {
        self.stopped.cancelled().await;
    }

    /// Withdraw this provider only. Keep driving an embedded host until this returns.
    pub async fn shutdown(self) -> Result<()> {
        // The daemon removes the routes before closing the connection. A plain
        // QUIC close would not let the app know when it can publish the IDs again.
        let withdraw = async {
            let mut wire = network::open(&self.conn).await?;
            network::send(&mut wire, &()).await?;
            self.conn.closed().await;
            Ok(())
        };
        let result = if self.conn.close_reason().is_some() {
            Ok(())
        } else {
            timeout(DEADLINE, withdraw)
                .await
                .unwrap_or(Err(Error::Busy))
        };
        self.disconnect().await;
        result
    }

    // A replacement daemon has a distinct loopback identity. Before publishing
    // there, abandon the old transport and wait for all local writer releases.
    pub(crate) async fn disconnect(&self) {
        self.conn.close(0u32.into(), b"withdrawn");
        self.stopped().await;
    }
}

impl Drop for Publication {
    fn drop(&mut self) {
        self.conn.close(0u32.into(), b"withdrawn");
    }
}

impl DeviceClient {
    /// List only sessions the application has already shared with this host.
    /// This is local; no session IDs are sent to the device.
    pub async fn publishable_sessions(&self, host: &Host) -> Result<Vec<SessionId>> {
        host.sessions(self.id()).await
    }

    /// Publish explicitly selected existing sessions over the device's local endpoint.
    /// The owner must approve this app key with [`super::Control::SetPublisher`].
    /// An ordinary app approval cannot publish. No device key or listening address
    /// is needed. Each app can have one active publication, up to 256 sessions.
    ///
    /// Use `Arc::new(host)` to retain the host across reconnections. For an embedded
    /// host, keep pumping the application owner during registration and shutdown.
    /// Only trust the configured device: it authenticates peers and enforces grants.
    pub async fn publish(&self, host: Arc<Host>, sessions: Vec<SessionId>) -> Result<Publication> {
        self.publish_with_config(host, sessions, crate::ServerConfig::default())
            .await
    }

    /// Publish with owner-selected local stream capacity and deadlines.
    /// This does not change the device daemon's separate admission policy.
    pub async fn publish_with_config(
        &self,
        host: Arc<Host>,
        sessions: Vec<SessionId>,
        config: crate::ServerConfig,
    ) -> Result<Publication> {
        config.validate()?;
        if sessions.is_empty() || sessions.len() > MAX_SESSIONS {
            return Err(Error::Invalid("select 1 to 256 sessions".into()));
        }
        let membership = host.membership();
        let available = self.publishable_sessions(&host).await?;
        if sessions.iter().any(|id| !available.contains(id)) {
            return Err(Error::Invalid("session is not shared by this host".into()));
        }
        let conn = self.register(sessions.clone()).await?;
        let publication = Publication {
            conn: conn.clone(),
            stopped: CancellationToken::new(),
            config,
        };
        let guard = publication.stopped.clone().drop_guard();
        tokio::spawn(async move {
            let _guard = guard;
            serve(conn, host, sessions, membership, config).await;
        });
        Ok(publication)
    }
}

async fn serve(
    conn: Connection,
    host: Arc<Host>,
    sessions: Vec<SessionId>,
    mut membership: watch::Receiver<()>,
    config: crate::ServerConfig,
) {
    let stop = CancellationToken::new();
    let delivery = crate::images::Delivery::new(&conn);
    let mut streams = FuturesUnordered::new();
    loop {
        tokio::select! {
            biased;
            _ = conn.closed() => break,
            _ = membership.changed() => break,
            Some(_) = streams.next(), if !streams.is_empty() => {},
            stream = network::accept_stream(&conn), if streams.len() < config.provider_streams() => {
                let Ok(wire) = stream else { break };
                streams.push(handle(
                    wire,
                    &host,
                    &sessions,
                    &stop,
                    &conn,
                    &delivery,
                    config,
                ));
            }
        }
    }
    conn.close(0u32.into(), b"provider stopped");
    stop.cancel();
    while streams.next().await.is_some() {}
}

async fn handle(
    mut wire: Wire,
    host: &Host,
    sessions: &[SessionId],
    stop: &CancellationToken,
    conn: &Connection,
    delivery: &crate::images::Delivery<'_>,
    config: crate::ServerConfig,
) -> Result<()> {
    let device = conn.remote_id();
    let engine_errors = super::rpc::engine_errors(conn);
    let remote_errors = super::rpc::remote_errors(conn);
    let session_images = super::rpc::provider_images(conn);
    let opening = timeout(
        config.handshake_timeout,
        network::receive::<Open>(&mut wire),
    )
    .await
    .map_err(|_| Error::Busy)??;
    let expires = match &opening {
        Open::AttachControlled { expires, .. } => *expires,
        _ => None,
    };
    match opening {
        Open::Images { attachment, plan } => {
            let known = plan.known.clone();
            let result = tokio::select! {
                biased;
                _ = stop.cancelled() => return Ok(()),
                _ = wire.cancelled() => return Ok(()),
                result = host.images(attachment, device, Access::READ_ONLY, plan) => result,
            };
            let batch = match result {
                Ok(batch) => batch,
                Err(error) => {
                    return server::reply(
                        &mut wire,
                        Err(error),
                        engine_errors,
                        remote_errors,
                        config.reply_timeout,
                    )
                    .await;
                }
            };
            server::reply(
                &mut wire,
                Ok(crate::Response::Ok),
                engine_errors,
                remote_errors,
                config.reply_timeout,
            )
            .await?;
            tokio::select! {
                biased;
                _ = stop.cancelled() => Ok(()),
                result = timeout(config.reply_timeout, crate::images::send(&mut wire, batch, known, delivery)) => {
                    result.map_err(|_| Error::Busy)?
                }
            }
        }
        Open::CollaborationWatch { attachment, since } => {
            let result = tokio::select! {
                biased;
                _ = stop.cancelled() => return Ok(()),
                _ = network::receive::<()>(&mut wire) => return Ok(()),
                result = host.call(attachment, device, Access::READ_ONLY, Request::CollaborationWatch { since }) => result,
            };
            server::reply(
                &mut wire,
                result.map(|response| response.with_image_support(session_images)),
                engine_errors,
                remote_errors,
                config.reply_timeout,
            )
            .await
        }
        Open::SemanticWatch { attachment, since } => {
            let result = tokio::select! {
                biased;
                _ = stop.cancelled() => return Ok(()),
                _ = network::receive::<()>(&mut wire) => return Ok(()),
                result = host.call(
                    attachment,
                    device,
                    Access { history: true, ..Access::READ_ONLY },
                    Request::SemanticWatch { since },
                ) => result,
            };
            server::reply(
                &mut wire,
                result.map(|response| response.with_image_support(session_images)),
                engine_errors,
                remote_errors,
                config.reply_timeout,
            )
            .await
        }
        Open::Watch {
            attachment,
            since,
            visible,
        } => {
            let request = if visible {
                Request::ViewWatch { since }
            } else {
                Request::Watch { since }
            };
            let result = tokio::select! {
                biased;
                _ = stop.cancelled() => return Ok(()),
                _ = network::receive::<()>(&mut wire) => return Ok(()),
                result = host.call(attachment, device, Access::READ_ONLY, request) => result,
            };
            server::reply(
                &mut wire,
                result.map(|response| response.with_image_support(session_images)),
                engine_errors,
                remote_errors,
                config.reply_timeout,
            )
            .await
        }
        Open::Attach {
            session,
            peer,
            access,
        }
        | Open::AttachControlled {
            session,
            peer,
            access,
            ..
        } => {
            if !sessions.contains(&session) {
                return Err(Error::Denied);
            }
            // Private app-generated attachment IDs never cross the remote protocol.
            let id = Uuid::new_v4();
            let run = async {
                let attached = host
                    .call(
                        id,
                        peer,
                        access,
                        Request::AttachControlled {
                            session,
                            write: access.write,
                            expires,
                        },
                    )
                    .await
                    .is_ok();
                network::send(&mut wire, &attached.then_some(id)).await?;
                if !attached {
                    return Ok(false);
                }
                while let Some(request) = network::receive::<Option<Request>>(&mut wire).await? {
                    if request.is_independent()
                        || matches!(request, Request::Attach { .. } | Request::List)
                        || matches!(request, Request::AttachControlled { session: next, .. } if next != session)
                    {
                        return Err(Error::Denied);
                    }
                    server::reply(
                        &mut wire,
                        host.call(id, peer, access, request)
                            .await
                            .map(|response| response.with_image_support(session_images)),
                        engine_errors,
                        remote_errors,
                        config.reply_timeout,
                    )
                    .await?;
                }
                Ok(true)
            };
            let finished = tokio::select! {
                biased;
                _ = stop.cancelled() => Ok(false),
                result = run => result,
            };
            host.disconnect(id).await;
            if finished? {
                network::send(&mut wire, &()).await?;
            }
            Ok(())
        }
    }
}
