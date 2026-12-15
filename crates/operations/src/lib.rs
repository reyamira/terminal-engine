#![forbid(unsafe_code)]

pub mod contract;
mod engine;
pub mod mcp;

use contract::{Failure, TerminalContract};
use opcon::Surface;
use std::{collections::BTreeSet, sync::Arc};
use tokio_util::sync::CancellationToken;

/// Runtime authority, independent of argument projection and tool annotations.
#[derive(Clone, Default)]
pub struct Permissions {
    control: BTreeSet<String>,
}

impl Permissions {
    pub fn read_only() -> Self {
        Self::default()
    }

    pub fn all() -> Self {
        Self {
            control: ["spawn", "send", "resize", "terminate"]
                .map(String::from)
                .into(),
        }
    }

    pub fn allow(mut self, operation: &str) -> Result<Self, Failure> {
        if !matches!(operation, "spawn" | "send" | "resize" | "terminate") {
            return Err(Failure::new(
                "invalid_permission",
                "Expected spawn, send, resize, or terminate.",
            ));
        }
        self.control.insert(operation.into());
        Ok(self)
    }

    fn authorize(&self, operation: &str) -> Result<(), Failure> {
        if matches!(operation, "observe" | "wait") || self.control.contains(operation) {
            Ok(())
        } else {
            Err(Failure::new(
                "permission_denied",
                format!("The server has not granted {operation} permission."),
            ))
        }
    }
}

/// Cloneable handle to one scheduler owner. Dropping the final handle closes all sessions.
#[derive(Clone)]
pub struct Client {
    connection: Arc<engine::Connection>,
    permissions: Permissions,
}

impl Client {
    pub fn new(permissions: Permissions) -> Result<Self, Failure> {
        TerminalContract::try_registry().map_err(|error| Failure::from(error.clone()))?;
        Ok(Self {
            connection: Arc::new(engine::Connection::new()?),
            permissions,
        })
    }

    /// Prepare public arguments, check host authority, then dispatch on the owner thread.
    /// Cancelling or dropping this future cancels a pending wait, not its session.
    pub async fn call(
        &self,
        surface: Surface,
        tool: &str,
        arguments: serde_json::Value,
        cancellation: CancellationToken,
    ) -> Result<serde_json::Value, Failure> {
        let prepared = TerminalContract::registry().prepare(surface, tool, arguments)?;
        self.permissions.authorize(&prepared.operation)?;
        let request = TerminalContract::decode(prepared)?;
        self.connection.call(request, cancellation).await
    }
}

#[cfg(test)]
mod tests;
