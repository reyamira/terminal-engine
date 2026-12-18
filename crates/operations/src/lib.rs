//! Reusable terminal operation contracts and an optional standalone scheduler owner.
//!
//! # Embedding contract
//!
//! [`TerminalOperations`] accepts the host's scheduler on each call. It never
//! starts another scheduler, services output, or waits. The host services its
//! scheduler, dispatches application requests, polls [`PendingOperation`] with
//! the same update batch, then waits until the earliest returned deadline.
//! Pending work defaults to 128 retained operations; hosts can configure this limit.
//! Drop completed work to release its slot. Cancellation wakes the scheduler.
//! Dropping work stops future input but cannot retract input already submitted.
//! With `standalone`, `Client` supplies a bounded scheduler owner.
//! Host-granted [`Permissions`] apply to typed and projected calls.
//!
//! # Driving pending work
//!
//! Keep scheduler service and pending-operation polling on the owner thread.
//! Dispatch queued host requests before service. Pass one update batch to all
//! pending operations, then wait until the earliest pending deadline.
//! A deadline at or before the current time means resume now, not sleep.
//! With multiple operations, include every returned deadline and the host's timers.
//!
//! This helper drives one operation when no other host work needs dispatch.
//! An application event loop should perform these same steps for its full pending set.
//!
//! ```no_run
//! use std::time::Instant;
//! use serde_json::Value;
//! use terminal_engine::Scheduler;
//! use terminal_engine_operations::{OperationPoll, PendingOperation, contract::Failure};
//!
//! fn finish(
//!     scheduler: &mut Scheduler,
//!     mut operation: PendingOperation,
//! ) -> Result<Value, Failure> {
//!     loop {
//!         let updates = scheduler.service();
//!         match operation.poll_updates(scheduler, &updates)? {
//!             OperationPoll::Complete(value) => return Ok(value),
//!             OperationPoll::Pending { deadline } => {
//!                 scheduler.wait(Some(deadline.saturating_duration_since(Instant::now())));
//!             }
//!         }
//!     }
//! } // Returning or failing drops the operation and releases its admission slot.
//! ```
//!
//! Cancellation stops future work, not bytes already submitted to a transport.
//! Interaction receipts prove admission; query delivery separately before reporting
//! OS acceptance. Neither a receipt nor terminal output proves program execution.
//!
//! # Operation contracts
//!
//! Import [`Surface`] from this crate to match the Opcon version used by the
//! generated contracts. Opcon 0.5 replaces `javascript_metadata()` with a
//! manifest for each surface. Its fingerprint identifies the contract, not the caller.
//!
//! ```
//! use terminal_engine_operations::{Surface, contract::TerminalContract};
//!
//! let cli = TerminalContract::manifest(Surface::Cli);
//! let mcp = TerminalContract::manifest(Surface::Mcp);
//! assert_ne!(cli.fingerprint, mcp.fingerprint);
//! ```
//!
//! Opcon supplies compiled schema registries, independent surface projections,
//! typed decoding, and schema-based TypeScript generation.
//! It validates projected arguments before canonical arguments and rejects
//! rename collisions. Its discovery metadata does not grant runtime authority.
//! It supplies neither scheduler ownership, pending-work admission, cancellation,
//! nor transport delivery proof; this crate must retain those runtime boundaries.
//! Schema-based bindings avoid adding duplicate TypeScript derives to engine types.
//! Integer bindings preserve `number | bigint`; clients need a lossless JSON codec.
//!
//! Terma's operation contracts separate terminal payloads from session selection
//! and transport envelopes. This crate follows that separation through typed
//! requests and host execution. Terma workspace, semantic-provider, named-session,
//! recording, and attachment policies remain application responsibilities.
//! `interact` uses native typed input and structured engine conditions rather
//! than importing Terma's process discovery or application-specific text rules.
//! Read-only `capture` returns native hold and parser-drain evidence, including
//! diagnostic snapshots on timeout. Its release fail-safe never changes native state.
//! `typescript::generate` exports projected successful payloads, not MCP envelopes.

#![forbid(unsafe_code)]

pub mod capture;
pub mod contract;
pub mod document;
#[cfg(feature = "standalone")]
mod engine;
pub mod host;
pub mod launch;
#[cfg(all(feature = "persistent", unix))]
pub mod local_socket;
#[cfg(feature = "mcp")]
pub mod mcp;
#[cfg(all(feature = "persistent", unix))]
pub mod persistent;
pub mod policy;
pub mod projection;
#[cfg(feature = "remote")]
pub mod remote;
mod serialization;
#[cfg(feature = "typescript")]
pub mod typescript;
pub mod workflow;

use contract::Failure;
#[cfg(feature = "standalone")]
use contract::TerminalContract;
use std::collections::BTreeSet;
#[cfg(feature = "standalone")]
use std::sync::Arc;
#[cfg(feature = "standalone")]
use tokio_util::sync::CancellationToken;

pub use host::{Operation, OperationPoll, PendingOperation, TerminalOperations};
pub use opcon::Surface;

/// Runtime authority, independent of argument projection and tool annotations.
/// Read-only calls can disclose terminal text and metadata from reachable sessions.
/// The host must authenticate callers and restrict session access separately.
/// Grants authorize admission; cancel pending work when host authority ends.
#[derive(Clone, Default)]
pub struct Permissions {
    control: BTreeSet<String>,
}

impl Permissions {
    const CONTROL_OPERATIONS: &[&str] = &[
        "spawn",
        "send",
        "interact",
        "resize",
        "terminate",
        "document",
        "workflow",
        #[cfg(feature = "remote")]
        "claim",
        #[cfg(feature = "remote")]
        "history",
        #[cfg(feature = "remote")]
        "checkpoint",
    ];

    pub fn read_only() -> Self {
        Self::default()
    }

    pub fn all() -> Self {
        Self {
            control: Self::CONTROL_OPERATIONS
                .iter()
                .map(|operation| (*operation).to_owned())
                .collect(),
        }
    }

    pub fn allow(mut self, operation: &str) -> Result<Self, Failure> {
        if !Self::CONTROL_OPERATIONS.contains(&operation) {
            return Err(Failure::new(
                "invalid_permission",
                "Unknown control operation.",
            ));
        }
        self.control.insert(operation.into());
        Ok(self)
    }

    fn authorize(&self, operation: &str) -> Result<(), Failure> {
        if matches!(
            operation,
            "observe" | "wait" | "capture" | "delivery" | "diagnostics" | "effective_config"
        ) || (matches!(
            operation,
            "document_start"
                | "document_stop"
                | "document_clear"
                | "document_history"
                | "document_search"
                | "document_page"
                | "document_output"
                | "document_export"
        ) && self.control.contains("document"))
            || (operation == "submit_reply" && self.control.contains("send"))
            || self.control.contains(operation)
        {
            Ok(())
        } else {
            Err(Failure::new(
                "permission_denied",
                format!("The server has not granted {operation} permission."),
            ))
        }
    }

    fn authorize_request(&self, request: &contract::TerminalRequest) -> Result<(), Failure> {
        self.authorize(contract::TerminalContract::operation_name(request))?;
        if let contract::TerminalRequest::Workflow { request } = request
            && request.has_input()
        {
            self.authorize("send")?;
        }
        Ok(())
    }

    #[cfg(feature = "remote")]
    fn authorize_remote_request(
        &self,
        request: &remote::contract::RemoteRequest,
    ) -> Result<(), Failure> {
        use remote::contract::{RemoteContract, RemoteRequest};
        match request {
            RemoteRequest::Identity { .. }
            | RemoteRequest::List { .. }
            | RemoteRequest::Attach { .. }
            | RemoteRequest::Release { .. }
            | RemoteRequest::Sync { .. }
            | RemoteRequest::Watch { .. }
            | RemoteRequest::Receipt { .. } => Ok(()),
            RemoteRequest::SemanticSnapshot { .. } | RemoteRequest::SemanticWatch { .. } => {
                self.authorize("history")
            }
            _ => self.authorize(RemoteContract::operation_name(request)),
        }
    }
}

/// Cloneable handle to one scheduler owner. Dropping the final handle closes all sessions.
#[cfg(feature = "standalone")]
#[derive(Clone)]
pub struct Client {
    connection: Arc<engine::Connection>,
}

#[cfg(feature = "standalone")]
impl Client {
    pub fn new(permissions: Permissions) -> Result<Self, Failure> {
        Self::with_policies(
            permissions,
            policy::OperationPolicies::default(),
            policy::OwnerPolicy::default(),
        )
    }

    /// Configure the maximum concurrent waits and interactions for this owner.
    pub fn with_pending_limit(
        permissions: Permissions,
        limit: std::num::NonZeroUsize,
    ) -> Result<Self, Failure> {
        let mut policies = policy::OperationPolicies::default();
        policies.pending_limit = limit;
        Self::with_policies(permissions, policies, policy::OwnerPolicy::default())
    }

    /// Configure independent operation and scheduling policy families.
    pub fn with_policies(
        permissions: Permissions,
        policies: policy::OperationPolicies,
        owner: policy::OwnerPolicy,
    ) -> Result<Self, Failure> {
        TerminalContract::try_registry().map_err(|error| Failure::from(error.clone()))?;
        Ok(Self {
            connection: Arc::new(engine::Connection::with_policies(
                permissions,
                policies,
                owner,
            )?),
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
        self.call_pinned(surface, tool, arguments, None, cancellation)
            .await
    }

    /// Reject a supplied identity or manifest before authority checks or owner dispatch.
    pub async fn call_pinned(
        &self,
        surface: Surface,
        tool: &str,
        arguments: serde_json::Value,
        pin: Option<&serde_json::Value>,
        cancellation: CancellationToken,
    ) -> Result<serde_json::Value, Failure> {
        projection::verify_pin(TerminalContract::registry(), surface.clone(), pin)?;
        let request = TerminalContract::prepare(surface, tool, arguments)?;
        self.dispatch(request, cancellation).await
    }

    /// Dispatch a prepared typed request with this handle's host permissions.
    pub(crate) async fn dispatch(
        &self,
        request: contract::TerminalRequest,
        cancellation: CancellationToken,
    ) -> Result<serde_json::Value, Failure> {
        self.connection.call(request, cancellation).await
    }
}

#[cfg(all(test, feature = "standalone"))]
mod tests;

#[cfg(test)]
mod host_tests;
