//! Optional Opcon operations over authenticated remote terminal connections.
//!
//! Local permissions restrict calls before dispatch. They never grant host access:
//! the remote server separately authorizes the client's endpoint identity.
//! Reconnect restores attachment only, never input ownership or uncertain input.

pub mod contract;

use crate::{Permissions, contract::Failure};
use contract::{RemoteContract, RemoteRequest};
use opcon::Surface;
use serde_json::Value;
use std::sync::Arc;
use terminal_engine_remote::{
    Client, Cursor, EndpointAddr, EndpointId, Network, Request, Response,
};
use tokio_util::sync::CancellationToken;

/// Cloneable operation adapter. All clones share one attachment and writer lease.
#[derive(Clone)]
pub struct RemoteOperations {
    client: Arc<Client>,
    permissions: Permissions,
}

impl RemoteOperations {
    pub async fn connect(
        network: Network,
        address: EndpointAddr,
        permissions: Permissions,
    ) -> Result<Self, Failure> {
        RemoteContract::try_registry().map_err(|error| Failure::from(error.clone()))?;
        let client = Client::connect(network, address).await.map_err(failure)?;
        Ok(Self::from_client(client, permissions))
    }

    /// Use an existing authenticated connection without changing its access policy.
    pub fn from_client(client: Client, permissions: Permissions) -> Self {
        Self {
            client: Arc::new(client),
            permissions,
        }
    }

    pub fn id(&self) -> EndpointId {
        self.client.id()
    }

    pub async fn close(&self) {
        self.client.close().await;
    }

    /// Decode the selected surface before checking runtime authority.
    pub async fn call(
        &self,
        surface: Surface,
        tool: &str,
        arguments: Value,
        cancellation: CancellationToken,
    ) -> Result<Value, Failure> {
        self.call_pinned(surface, tool, arguments, None, cancellation)
            .await
    }

    /// Verify the adapter's surface identity before changing attachment or input state.
    pub async fn call_pinned(
        &self,
        surface: Surface,
        tool: &str,
        arguments: Value,
        pin: Option<&Value>,
        cancellation: CancellationToken,
    ) -> Result<Value, Failure> {
        crate::projection::verify_pin(RemoteContract::registry(), surface.clone(), pin)?;
        self.execute(
            RemoteContract::prepare(surface, tool, arguments)?,
            cancellation,
        )
        .await
    }

    /// Typed calls use the same permission checks as projected calls.
    pub async fn execute(
        &self,
        request: RemoteRequest,
        cancellation: CancellationToken,
    ) -> Result<Value, Failure> {
        if cancellation.is_cancelled() {
            return Err(Failure::new(
                "cancelled",
                "The operation was cancelled before dispatch.",
            ));
        }
        let (request, mutation) = match request {
            RemoteRequest::Identity { .. } => {
                return Ok(serde_json::json!({"endpoint": self.id()}));
            }
            RemoteRequest::Diagnostics { .. } => return Ok(self.client.diagnostics().await),
            RemoteRequest::List { .. } => (Request::List, false),
            RemoteRequest::Attach { request } => (
                Request::Attach {
                    session: session(request.session_id)?,
                },
                true,
            ),
            RemoteRequest::Claim { .. } => {
                self.permissions.authorize("claim")?;
                (Request::Claim, true)
            }
            RemoteRequest::Release { .. } => (Request::Release, true),
            RemoteRequest::Sync { request } => (
                Request::Sync {
                    since: request.since.map(cursor).transpose()?,
                },
                false,
            ),
            RemoteRequest::Watch { request } => (
                Request::Watch {
                    since: cursor(request.since)?,
                },
                false,
            ),
            RemoteRequest::SemanticSnapshot { .. } => {
                self.permissions.authorize("history")?;
                (Request::SemanticWatch { since: None }, false)
            }
            RemoteRequest::SemanticWatch { request } => {
                self.permissions.authorize("history")?;
                let since = request
                    .since
                    .map(|cursor| {
                        Ok::<_, Failure>(terminal_engine_remote::SemanticCursor {
                            session: session(cursor.session)?,
                            revision: cursor.revision,
                            enabled: cursor.enabled,
                        })
                    })
                    .transpose()?;
                (Request::SemanticWatch { since }, false)
            }
            RemoteRequest::Send { request } => {
                self.permissions.authorize("send")?;
                let bytes = request.text.into_bytes();
                if bytes.len() > terminal_engine_remote::MAX_INPUT {
                    return Err(Failure::new(
                        "invalid_arguments",
                        "Input exceeds the remote byte limit.",
                    ));
                }
                (
                    Request::Input {
                        id: input_id(&request.id)?,
                        bytes,
                    },
                    true,
                )
            }
            RemoteRequest::Receipt { request } => (
                Request::Receipt {
                    id: input_id(&request.id)?,
                },
                false,
            ),
            RemoteRequest::Resize { request } => {
                self.permissions.authorize("resize")?;
                (
                    Request::Resize {
                        columns: request.columns,
                        rows: request.rows,
                    },
                    true,
                )
            }
            RemoteRequest::History { request } => {
                self.permissions.authorize("history")?;
                (
                    Request::History {
                        after: request.after,
                        limit: request.limit,
                    },
                    false,
                )
            }
            RemoteRequest::Checkpoint { .. } => {
                self.permissions.authorize("checkpoint")?;
                (Request::Checkpoint, false)
            }
        };
        let response = tokio::select! {
            biased;
            result = self.client.call(request) => result.map_err(failure)?,
            _ = cancellation.cancelled() => {
                // Dropping the core call closes an uncertain ordered stream. Never replay input.
                return Err(if mutation {
                    Failure::new("uncertain", "The operation was cancelled after dispatch. Its effect is unknown; do not replay input. Query its receipt.")
                } else {
                    Failure::new("cancelled", "The remote read was cancelled.")
                });
            }
        };
        if let Response::Failure(message) = response {
            return Err(Failure::new("remote_error", message));
        }
        serde_json::to_value(response).map_err(|error| Failure::new("encode_error", error))
    }
}

fn session(value: String) -> Result<terminal_engine_remote::SessionId, Failure> {
    serde_json::from_value(Value::String(value))
        .map_err(|error| Failure::new("invalid_arguments", error))
}

fn cursor(value: contract::Cursor) -> Result<Cursor, Failure> {
    Ok(Cursor {
        session: session(value.session)?,
        sequence: value.sequence,
    })
}

fn input_id(value: &str) -> Result<terminal_engine_remote::Uuid, Failure> {
    terminal_engine_remote::Uuid::parse_str(value)
        .map_err(|error| Failure::new("invalid_arguments", error))
}

fn failure(error: terminal_engine_remote::Error) -> Failure {
    use terminal_engine_remote::Error;
    let code = match &error {
        Error::Denied => "permission_denied",
        Error::Invalid(_) => "invalid_arguments",
        Error::Disconnected(_) => "disconnected",
        Error::Uncertain(_) => "uncertain",
        Error::Busy => "busy",
        Error::Io(_) => "io_error",
        Error::Remote(_) => "remote_error",
    };
    Failure::new(code, error)
}

#[cfg(test)]
mod tests;
