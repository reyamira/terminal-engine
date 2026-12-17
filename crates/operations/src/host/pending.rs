//! Pending operation polling, cancellation, and result evidence.

use super::{PendingPermit, capture, encode};
use crate::contract::{self, Failure, Snapshot, TerminalContract};
use serde_json::Value;
use std::time::Instant;
use terminal_engine::{
    Scheduler, SessionId, SessionUpdate,
    automation::{self, Sequence, Subscription},
};

pub enum OperationPoll {
    Pending { deadline: Instant },
    Complete(Value),
}

pub(super) enum Task {
    Wait(Subscription),
    Interact { id: SessionId, sequence: Sequence },
    Capture(automation::Capture),
    Workflow(automation::workflow::Workflow),
}

/// Pending work never owns, services, or blocks the host's scheduler.
/// Drop it to stop execution. Already submitted input is not undone or retried.
pub struct PendingOperation {
    pub(super) task: Task,
    pub(super) _permit: PendingPermit,
}

impl PendingOperation {
    pub fn cancellation_handle(&self) -> automation::Cancel {
        match &self.task {
            Task::Wait(wait) => wait.cancellation_handle(),
            Task::Interact { sequence, .. } => sequence.cancellation_handle(),
            Task::Capture(capture) => capture.cancellation_handle(),
            Task::Workflow(workflow) => workflow.cancellation_handle(),
        }
    }

    pub fn deadline(&self) -> Instant {
        match &self.task {
            Task::Wait(wait) => wait.deadline(),
            Task::Interact { sequence, .. } => sequence.deadline(),
            Task::Capture(capture) => capture.deadline(),
            Task::Workflow(workflow) => workflow.deadline(),
        }
    }

    /// Poll after host mutations and scheduler service, forwarding the same update batch.
    /// Drop this operation after completion to release its admission slot.
    /// The returned deadline is the only timer needed for this operation.
    pub fn poll_updates(
        &mut self,
        scheduler: &mut Scheduler,
        updates: &[SessionUpdate],
    ) -> Result<OperationPoll, Failure> {
        match &mut self.task {
            Task::Wait(wait) => match wait
                .poll_updates(scheduler, updates)
                .map_err(Failure::from)?
            {
                automation::Poll::Pending { deadline } => Ok(OperationPoll::Pending { deadline }),
                automation::Poll::Matched(observation) => Ok(OperationPoll::Complete(encode(
                    Snapshot::from(observation),
                )?)),
            },
            Task::Interact { id, sequence } => {
                let result = sequence.poll_updates(scheduler, updates);
                let (observation, mut failure) = match result {
                    Ok(automation::Poll::Pending { deadline }) => {
                        return Ok(OperationPoll::Pending { deadline });
                    }
                    Ok(automation::Poll::Matched(observation)) => {
                        (Some(Snapshot::from(observation)), None)
                    }
                    Err(error) => (None, Some(Failure::from(error))),
                };
                let snapshot = observation.or_else(|| match capture(scheduler, *id) {
                    Ok(snapshot) => Some(snapshot),
                    Err(error) => {
                        failure.get_or_insert(error);
                        None
                    }
                });
                Ok(OperationPoll::Complete(encode(contract::Interaction {
                    receipts: sequence.input_receipts().to_vec(),
                    snapshot,
                    failure,
                })?))
            }
            Task::Capture(capture) => {
                match capture
                    .poll_updates(scheduler, updates)
                    .map_err(Failure::from)?
                {
                    automation::CapturePoll::Pending { deadline } => {
                        Ok(OperationPoll::Pending { deadline })
                    }
                    automation::CapturePoll::Complete(outcome) => {
                        Ok(OperationPoll::Complete(encode(crate::capture::Captured {
                            status: outcome.status.into(),
                            snapshot: outcome.observation.into(),
                            evidence: outcome.evidence.into(),
                        })?))
                    }
                }
            }
            Task::Workflow(workflow) => match workflow
                .poll_updates(scheduler, updates)
                .map_err(Failure::from)?
            {
                automation::workflow::WorkflowPoll::Pending { deadline } => {
                    Ok(OperationPoll::Pending { deadline })
                }
                automation::workflow::WorkflowPoll::Completed(output) => {
                    let value = encode(output)?;
                    TerminalContract::try_registry()
                        .map_err(|error| Failure::from(error.clone()))?
                        .validate_output("workflow", &value)?;
                    Ok(OperationPoll::Complete(value))
                }
            },
        }
    }
}
