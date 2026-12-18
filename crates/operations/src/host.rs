//! Terminal operations on a scheduler supplied by the embedding host.

mod pending;

use pending::Task;
pub use pending::{OperationPoll, PendingOperation};

use crate::{
    Permissions,
    contract::{self, Failure, Snapshot, TerminalContract, TerminalRequest},
};
use opcon::Surface;
use serde_json::Value;
use std::{
    num::NonZeroUsize,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use terminal_engine::{
    Scheduler, SessionId, SessionOptions,
    automation::{self, Sequence, Subscription},
};

pub(crate) const DEFAULT_PENDING_LIMIT: NonZeroUsize = NonZeroUsize::new(128).unwrap();

/// A completed result or work that the host must keep polling after scheduler service.
pub enum Operation {
    Complete(Value),
    Pending(PendingOperation),
}

struct PendingPermit(Arc<AtomicUsize>);
impl Drop for PendingPermit {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Reusable operation state with bounded pending work on a host-owned scheduler.
/// `latest` refers only to sessions spawned or explicitly selected through this instance.
pub struct TerminalOperations {
    permissions: Permissions,
    latest: Option<SessionId>,
    pending: Arc<AtomicUsize>,
    pending_limit: usize,
}

impl TerminalOperations {
    pub fn new(permissions: Permissions) -> Self {
        Self::with_pending_limit(permissions, DEFAULT_PENDING_LIMIT)
    }

    pub fn with_pending_limit(permissions: Permissions, limit: NonZeroUsize) -> Self {
        Self {
            permissions,
            latest: None,
            pending: Arc::new(AtomicUsize::new(0)),
            pending_limit: limit.get(),
        }
    }

    fn reserve_pending(&self) -> Result<PendingPermit, Failure> {
        self.pending
            .try_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                if count < self.pending_limit {
                    Some(count + 1)
                } else {
                    None
                }
            })
            .map_err(|_| Failure::new("overloaded", "The pending operation limit is reached."))?;
        Ok(PendingPermit(self.pending.clone()))
    }

    /// Select an existing host session without taking ownership of its scheduler.
    pub fn set_latest(&mut self, scheduler: &Scheduler, id: SessionId) -> Result<(), Failure> {
        scheduler.session(id).ok_or_else(missing)?;
        self.latest = Some(id);
        Ok(())
    }

    pub fn call(
        &mut self,
        scheduler: &mut Scheduler,
        surface: Surface,
        tool: &str,
        arguments: Value,
    ) -> Result<Operation, Failure> {
        self.call_pinned(scheduler, surface, tool, arguments, None)
    }

    /// Check an optional contract identity before preparing or dispatching a call.
    pub fn call_pinned(
        &mut self,
        scheduler: &mut Scheduler,
        surface: Surface,
        tool: &str,
        arguments: Value,
        pin: Option<&Value>,
    ) -> Result<Operation, Failure> {
        crate::projection::verify_pin(TerminalContract::registry(), surface.clone(), pin)?;
        self.dispatch(
            scheduler,
            TerminalContract::prepare(surface, tool, arguments)?,
        )
    }

    /// Dispatch a typed request from this service or an enclosing application service.
    /// Control authority is checked here, independently of public tool metadata.
    pub fn dispatch(
        &mut self,
        scheduler: &mut Scheduler,
        request: TerminalRequest,
    ) -> Result<Operation, Failure> {
        self.permissions.authorize_request(&request)?;
        let result = match request {
            TerminalRequest::Spawn { request } => {
                let mut command = std::process::Command::new(request.program);
                command.args(request.args);
                let options = {
                    let mut options: SessionOptions = SessionOptions::default();
                    options.cwd = request.cwd.map(Into::into);
                    options.columns = request.columns;
                    options.rows = request.rows;
                    options.shell_integration = false;
                    options
                };
                let id = scheduler
                    .spawn_command(options, command)
                    .map_err(Failure::from)?;
                self.latest = Some(id);
                encode(capture(scheduler, id)?)?
            }
            TerminalRequest::Observe { request } => encode(capture(
                scheduler,
                self.id(scheduler, &request.session_id)?,
            )?)?,
            TerminalRequest::Diagnostics { request } => {
                let id = self.id(scheduler, &request.session_id)?;
                encode(scheduler.session(id).ok_or_else(missing)?.diagnostics())?
            }
            TerminalRequest::Capture { request } => {
                let id = self.id(scheduler, &request.session_id)?;
                let permit = self.reserve_pending()?;
                let capture = automation::Capture::new(
                    scheduler,
                    id,
                    request.condition,
                    Duration::from_millis(request.timeout_ms),
                )
                .map_err(Failure::from)?
                .with_synchronization_timeout(Duration::from_millis(
                    request.synchronization_timeout_ms,
                ));
                return Ok(Operation::Pending(PendingOperation {
                    task: Task::Capture(capture),
                    _permit: permit,
                }));
            }
            TerminalRequest::Send { request } => {
                let id = self.id(scheduler, &request.session_id)?;
                let mut owned = false;
                let mut attempted = false;
                let mut send = |session: &mut terminal_engine::Session| {
                    owned = session.mode() == terminal_engine::SessionMode::Owned;
                    attempted = true;
                    session.send_tracked(request.text.as_bytes())
                };
                let result = if let Some(guard) = request.guard {
                    automation::conditional_action(scheduler, id, guard, send)
                } else {
                    scheduler
                        .with_session(id, &mut send)
                        .ok_or_else(missing)?
                        .1
                        .map_err(automation::Error::Session)
                };
                let (receipt, failure) = match result {
                    Ok(receipt) => (receipt, None),
                    // An attached host write can fail after delivering a prefix.
                    // It has no owned PTY receipt and must never suggest a retry.
                    Err(error) if attempted && !owned => (None, Some(Failure::from(error))),
                    Err(error) => return Err(Failure::from(error)),
                };
                encode(sent(scheduler, id, receipt, failure))?
            }
            TerminalRequest::Delivery { request } => {
                let session = scheduler
                    .session(request.receipt.session_id)
                    .ok_or_else(missing)?;
                encode(
                    session
                        .input_delivery(request.receipt)
                        .map_err(Failure::from)?,
                )?
            }
            TerminalRequest::Wait { request } => {
                let id = self.id(scheduler, &request.session_id)?;
                let permit = self.reserve_pending()?;
                let wait = Subscription::new(
                    scheduler,
                    id,
                    request.condition,
                    Duration::from_millis(request.timeout_ms),
                )
                .map_err(Failure::from)?;
                return Ok(Operation::Pending(PendingOperation {
                    task: Task::Wait(wait),
                    _permit: permit,
                }));
            }
            TerminalRequest::Interact { request } => {
                let id = self.id(scheduler, &request.session_id)?;
                let permit = self.reserve_pending()?;
                let mut sequence =
                    Sequence::new(scheduler, id, Duration::from_millis(request.timeout_ms))
                        .map_err(Failure::from)?;
                if let Some(guard) = request.guard {
                    sequence = sequence.with_guard(guard);
                }
                for action in request.actions {
                    sequence = match action {
                        contract::Action::Send { text, pace_ms } => {
                            sequence.send_paced(text.into_bytes(), Duration::from_millis(pace_ms))
                        }
                        contract::Action::Keyboard { input } => sequence.keyboard(input),
                        contract::Action::Mouse { input } => sequence.mouse(input),
                        contract::Action::Expect { condition } => sequence.expect(condition),
                        contract::Action::Delay { milliseconds } => {
                            sequence.delay(Duration::from_millis(milliseconds))
                        }
                    };
                }
                return Ok(Operation::Pending(PendingOperation {
                    task: Task::Interact { id, sequence },
                    _permit: permit,
                }));
            }
            TerminalRequest::Workflow { request } => {
                let spec = request.into_spec()?;
                let permit = self.reserve_pending()?;
                let workflow =
                    automation::workflow::Workflow::new(scheduler, spec).map_err(Failure::from)?;
                return Ok(Operation::Pending(PendingOperation {
                    task: Task::Workflow(workflow),
                    _permit: permit,
                }));
            }
            TerminalRequest::Resize { request } => {
                let id = self.id(scheduler, &request.session_id)?;
                scheduler
                    .with_session(id, |session| {
                        let info = session.info();
                        session.resize(
                            request.columns,
                            request.rows,
                            info.cell_width,
                            info.cell_height,
                        )
                    })
                    .ok_or_else(missing)?
                    .1
                    .map_err(Failure::from)?;
                encode(capture(scheduler, id)?)?
            }
            TerminalRequest::Terminate { request } => {
                let id = self.id(scheduler, &request.session_id)?;
                drop(scheduler.remove(id));
                if self.latest == Some(id) {
                    self.latest = None;
                }
                encode(contract::Terminated {
                    session_id: id.to_string(),
                })?
            }
            TerminalRequest::DocumentStart { request } => {
                let id = self.id(scheduler, &request.session_id)?;
                crate::document::start(scheduler, id, request)?
            }
            TerminalRequest::DocumentStop { request } => {
                let id = self.id(scheduler, &request.session_id)?;
                crate::document::stop(scheduler, id)?
            }
            TerminalRequest::DocumentClear { request } => {
                let id = self.id(scheduler, &request.session_id)?;
                crate::document::clear(scheduler, id)?
            }
            TerminalRequest::DocumentHistory { request } => {
                let id = self.id(scheduler, &request.session_id)?;
                crate::document::history(scheduler, id, request)?
            }
            TerminalRequest::DocumentSearch { request } => {
                let id = self.id(scheduler, &request.session_id)?;
                crate::document::search(scheduler, id, request)?
            }
            TerminalRequest::DocumentPage { request } => {
                let id = self.id(scheduler, &request.session_id)?;
                crate::document::page(scheduler, id, request)?
            }
            TerminalRequest::DocumentExport { request } => {
                let id = self.id(scheduler, &request.session_id)?;
                crate::document::export(scheduler, id, request)?
            }
        };
        Ok(Operation::Complete(result))
    }

    fn id(&self, scheduler: &Scheduler, value: &str) -> Result<SessionId, Failure> {
        let id = if value == "latest" {
            self.latest
                .ok_or_else(|| Failure::new("missing_session", "No latest session exists."))?
        } else {
            serde_json::from_value(Value::String(value.into())).map_err(|_| {
                Failure::new("invalid_session", "Expected a session UUID or latest.")
            })?
        };
        scheduler.session(id).map(|_| id).ok_or_else(missing)
    }
}

fn missing() -> Failure {
    Failure::new("missing_session", "The session does not exist.")
}
fn encode(value: impl serde::Serialize) -> Result<Value, Failure> {
    serde_json::to_value(value).map_err(|error| Failure::new("invalid_data", error))
}
fn capture(scheduler: &Scheduler, id: SessionId) -> Result<Snapshot, Failure> {
    automation::Observation::capture(scheduler.session(id).ok_or_else(missing)?)
        .map(Snapshot::from)
        .map_err(Failure::from)
}

fn sent(
    scheduler: &Scheduler,
    id: SessionId,
    receipt: Option<terminal_engine::InputReceipt>,
    mut failure: Option<Failure>,
) -> contract::Sent {
    let delivery = receipt.and_then(|receipt| {
        let result = scheduler
            .session(id)
            .ok_or_else(missing)
            .and_then(|session| session.input_delivery(receipt).map_err(Failure::from));
        match result {
            Ok(delivery) => Some(delivery),
            Err(error) => {
                failure.get_or_insert(error);
                None
            }
        }
    });
    let snapshot = match capture(scheduler, id) {
        Ok(snapshot) => Some(snapshot),
        Err(error) => {
            failure.get_or_insert(error);
            None
        }
    };
    contract::Sent {
        receipt,
        delivery,
        snapshot,
        failure,
    }
}
