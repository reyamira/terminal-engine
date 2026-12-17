//! An invitation-only client with a fresh in-memory key and no device registry.

use super::{
    discovery::Discovery,
    registry,
    rpc::{self, Enrollment},
};
use crate::{
    Client, EndpointAddr, EndpointId, Error, Network, RelayUrl, Request, Response, Result,
    SecretKey, SessionId,
};
use iroh::Endpoint;

/// One temporary observer. Each join uses a different key and terminal connection.
/// No key, host contact, or permanent enrollment is written to disk.
///
/// A share starts read-only. `request_control` asks for input; the host owner must
/// approve it before `Request::Claim` can acquire the session's writer lease.
/// Approval never takes a permanent device's lease. History needs separate consent;
/// file transfer is always forbidden. Treat host terminal content as untrusted.
///
/// Each observer can own a [`crate::Replica`] and independent local views:
/// ```no_run
/// # async fn example(ticket: &str) -> terminal_engine_remote::Result<()> {
/// use terminal_engine_remote::{Replica, device::Guest};
/// let guest = Guest::join(ticket, Vec::new()).await?;
/// let mut replica = Replica::new();
/// replica.sync(guest.client()).await?;
/// let mut view = replica.session()?.view()?;
/// view.scroll(terminal_engine::ScrollNavigation::Top)?;
/// // Local scrolling never resizes or scrolls the shared terminal.
/// guest.close().await;
/// # Ok(()) }
/// ```
/// Rebind a local view when a full sync replaces its replica session.
pub struct Guest {
    endpoint: Endpoint,
    host: EndpointAddr,
    client: Client,
    session: SessionId,
}

impl Guest {
    /// Redeem one temporary share, using only explicitly trusted relay servers.
    /// A permanent enrollment invitation is rejected without consuming it.
    pub async fn join(ticket: &str, relays: Vec<RelayUrl>) -> Result<Self> {
        let host = registry::destination(ticket)?;
        let endpoint = Network {
            secret: SecretKey::generate(),
            relays,
        }
        .bind_device(&Discovery::default())
        .await?;
        let result = async {
            if !rpc::enroll(
                &endpoint,
                host.clone(),
                Enrollment::GuestTicket(ticket.to_owned()),
            )
            .await?
            {
                return Err(Error::Denied);
            }
            let client = Client::connect_on(endpoint.clone(), host.clone()).await?;
            let session = match client.call(Request::List).await? {
                Response::Sessions(sessions) if sessions.len() == 1 => sessions[0],
                _ => {
                    return Err(Error::Invalid(
                        "guest requires exactly one shared session".into(),
                    ));
                }
            };
            match client.call(Request::Attach { session }).await? {
                Response::Attached(attached) if attached == session => Ok((client, session)),
                _ => Err(Error::Denied),
            }
        }
        .await;
        match result {
            Ok((client, session)) => Ok(Self {
                endpoint,
                host,
                client,
                session,
            }),
            Err(error) => {
                endpoint.close().await;
                Err(error)
            }
        }
    }

    pub fn id(&self) -> EndpointId {
        self.endpoint.id()
    }
    pub fn session(&self) -> SessionId {
        self.session
    }
    /// This connection retains its attachment during reconnect, but never its lease.
    pub fn client(&self) -> &Client {
        &self.client
    }

    /// Record a request only. Approval is a separate host-owner action.
    pub async fn request_control(&self) -> Result<()> {
        if rpc::enroll(
            &self.endpoint,
            self.host.clone(),
            Enrollment::RequestGuestControl,
        )
        .await?
        {
            Ok(())
        } else {
            Err(Error::Denied)
        }
    }

    /// Release this observer's transport and ephemeral key.
    pub async fn close(self) {
        self.client.close().await;
        self.endpoint.close().await;
    }
}
