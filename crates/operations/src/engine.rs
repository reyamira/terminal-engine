use crate::{
    Operation, OperationPoll, PendingOperation, Permissions, TerminalOperations,
    contract::{Failure, TerminalRequest},
    policy::{OperationPolicies, OwnerPolicy},
};
use std::{sync::mpsc::TrySendError, time::Instant};
use terminal_engine::{
    Scheduler, SchedulerWake, SessionUpdate,
    automation::owner::{Handler, Owner},
};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

pub(crate) struct Connection {
    owner: Owner<Call>,
}

struct Call {
    request: TerminalRequest,
    cancellation: CancellationToken,
    reply: oneshot::Sender<Result<serde_json::Value, Failure>>,
}

struct CancelOnDrop {
    token: CancellationToken,
    wake: SchedulerWake,
    armed: bool,
}
impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if self.armed {
            self.token.cancel();
            self.wake.wake();
        }
    }
}

impl Connection {
    pub(crate) fn with_policies(
        permissions: Permissions,
        policies: OperationPolicies,
        owner_policy: OwnerPolicy,
    ) -> Result<Self, Failure> {
        let mut operations = TerminalOperations::with_policies(permissions, policies)?;
        operations.set_owner_policy(owner_policy);
        let owner = Owner::spawn_with_config("terminal-operations", owner_policy, move || {
            Ok::<_, Failure>(Engine {
                scheduler: Scheduler::default(),
                operations,
                pending: Vec::new(),
            })
        })
        .map_err(|error| Failure::new("engine_start", error))?;
        Ok(Self { owner })
    }

    pub(crate) async fn call(
        &self,
        request: TerminalRequest,
        cancellation: CancellationToken,
    ) -> Result<serde_json::Value, Failure> {
        let token = cancellation.child_token();
        let mut guard = CancelOnDrop {
            token: token.clone(),
            wake: self.owner.wake_handle(),
            armed: true,
        };
        let (reply, mut response) = oneshot::channel();
        self.owner
            .send(Call {
                request,
                cancellation: token.clone(),
                reply,
            })
            .map_err(|error| match error {
                TrySendError::Full(_) => {
                    Failure::new("overloaded", "The session owner mailbox is full.")
                }
                TrySendError::Disconnected(_) => stopped(),
            })?;
        let result = tokio::select! {
            result = &mut response => result,
            _ = token.cancelled() => {
                // Cancellation stops future input, but accepted input still needs its receipt.
                self.owner.wake_handle().wake();
                response.await
            }
        };
        guard.armed = false;
        result.map_err(|_| stopped())?
    }
}

struct Pending {
    operation: PendingOperation,
    cancellation: CancellationToken,
    reply: oneshot::Sender<Result<serde_json::Value, Failure>>,
}

struct Engine {
    scheduler: Scheduler,
    operations: TerminalOperations,
    pending: Vec<Pending>,
}

fn stopped() -> Failure {
    Failure::new("engine_stopped", "The session owner has stopped.")
}

impl Handler for Engine {
    type Request = Call;

    fn scheduler(&mut self) -> &mut Scheduler {
        &mut self.scheduler
    }

    fn request(&mut self, call: Call) {
        if call.cancellation.is_cancelled() || call.reply.is_closed() {
            let _ = call.reply.send(Err(Failure::new(
                "cancelled",
                "The operation was cancelled.",
            )));
            return;
        }
        // Retire cancelled work through polling so accepted input keeps its receipt reply.
        if self
            .pending
            .iter()
            .any(|pending| pending.cancellation.is_cancelled() || pending.reply.is_closed())
        {
            self.poll(&[]);
        }
        match self.operations.dispatch(&mut self.scheduler, call.request) {
            Ok(Operation::Pending(operation)) => self.pending.push(Pending {
                operation,
                cancellation: call.cancellation,
                reply: call.reply,
            }),
            Ok(Operation::Complete(value)) => {
                let _ = call.reply.send(Ok(value));
            }
            Err(error) => {
                let _ = call.reply.send(Err(error));
            }
        }
    }

    fn poll(&mut self, updates: &[SessionUpdate]) -> Option<Instant> {
        let mut deadline: Option<Instant> = None;
        let mut index = 0;
        while index < self.pending.len() {
            let item = &mut self.pending[index];
            if item.cancellation.is_cancelled() || item.reply.is_closed() {
                item.operation.cancellation_handle().cancel();
            }
            let result = match item.operation.poll_updates(&mut self.scheduler, updates) {
                Ok(OperationPoll::Pending { deadline: due }) => {
                    deadline = Some(deadline.map_or(due, |current| current.min(due)));
                    index += 1;
                    continue;
                }
                Ok(OperationPoll::Complete(value)) => Ok(value),
                Err(error) => Err(error),
            };
            let item = self.pending.swap_remove(index);
            let _ = item.reply.send(result);
        }
        deadline
    }

    fn stopped(&mut self) {
        for pending in self.pending.drain(..) {
            let _ = pending.reply.send(Err(stopped()));
        }
    }
}
