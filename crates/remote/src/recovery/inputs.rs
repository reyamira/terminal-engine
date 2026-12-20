use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

use terminal_engine::InputDeliveryState;

use crate::{DeliveryState, Error, InputStatus, Response, Result, Uuid};

/// Content-free local submission state plus any authenticated receipt evidence.
/// `Unknown` receipts leave delivery uncertain; they never establish rejection.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct InputEvidence {
    pub id: Uuid,
    pub state: DeliveryState,
    pub receipt: Option<InputStatus>,
}

impl InputEvidence {
    fn merge_receipt(&mut self, status: InputStatus) {
        match (&mut self.receipt, status) {
            (
                Some(InputStatus::Accepted { delivery, .. }),
                InputStatus::Accepted {
                    delivery: update, ..
                },
            ) => {
                // Admission is immutable for a UUID; delivery evidence only advances.
                delivery.delivered_bytes = delivery.delivered_bytes.max(update.delivered_bytes);
                delivery.state = match (delivery.state, update.state) {
                    (InputDeliveryState::Delivered, _) | (_, InputDeliveryState::Delivered) => {
                        InputDeliveryState::Delivered
                    }
                    (InputDeliveryState::Closed, _) | (_, InputDeliveryState::Closed) => {
                        InputDeliveryState::Closed
                    }
                    _ => InputDeliveryState::Pending,
                };
            }
            (Some(InputStatus::Accepted { .. }), InputStatus::Unknown) => {}
            (receipt, status) => *receipt = Some(status),
        }
    }

    fn complete(&mut self, state: DeliveryState) {
        self.state = if matches!(&self.receipt, Some(InputStatus::Accepted { .. })) {
            DeliveryState::Accepted
        } else {
            state
        };
    }
}

pub(super) struct Inputs {
    capacity: usize,
    records: Mutex<BTreeMap<Uuid, InputEvidence>>,
}

impl Inputs {
    pub(super) fn new(capacity: usize) -> Self {
        Self {
            capacity,
            records: Mutex::new(BTreeMap::new()),
        }
    }

    pub(super) fn snapshot(&self) -> Vec<InputEvidence> {
        self.records.lock().unwrap().values().cloned().collect()
    }

    pub(super) fn begin(self: &Arc<Self>, id: Uuid) -> Result<Submission> {
        let mut records = self.records.lock().unwrap();
        if records.contains_key(&id) {
            return Err(Error::Invalid(
                "input UUID is already tracked; do not repeat input".into(),
            ));
        }
        if records.len() == self.capacity {
            return Err(Error::Busy);
        }
        records.insert(
            id,
            InputEvidence {
                id,
                state: DeliveryState::Pending,
                receipt: None,
            },
        );
        Ok(Submission {
            inputs: self.clone(),
            id,
            finished: false,
        })
    }

    pub(super) fn forget(&self, id: Uuid) -> Result<bool> {
        let mut records = self.records.lock().unwrap();
        if records
            .get(&id)
            .is_some_and(|record| record.state == DeliveryState::Pending)
        {
            return Err(Error::Busy);
        }
        Ok(records.remove(&id).is_some())
    }

    pub(super) fn unresolved(&self) -> Vec<Uuid> {
        self.records
            .lock()
            .unwrap()
            .values()
            .filter(|record| {
                record.state == DeliveryState::Uncertain
                    || (record.state == DeliveryState::Accepted
                        && matches!(
                            &record.receipt, Some(InputStatus::Accepted { delivery, .. })
                            if delivery.state == InputDeliveryState::Pending
                        ))
            })
            .map(|record| record.id)
            .collect()
    }

    pub(super) fn reconcile(&self, id: Uuid, status: InputStatus) {
        if let Some(record) = self.records.lock().unwrap().get_mut(&id) {
            if record.state == DeliveryState::Rejected {
                return;
            }
            // A lookup can finish before the submission. Retain its evidence,
            // but keep the reservation until submission completion or cancellation.
            record.merge_receipt(status);
            if record.state != DeliveryState::Pending {
                record.complete(record.state);
            }
        }
    }
}

pub(super) struct Submission {
    inputs: Arc<Inputs>,
    id: Uuid,
    finished: bool,
}

impl Submission {
    pub(super) fn finish(mut self, result: &Result<Response>) {
        let mut records = self.inputs.records.lock().unwrap();
        if let Some(record) = records.get_mut(&self.id) {
            let state = match result {
                Ok(Response::Input(status @ InputStatus::Accepted { .. })) => {
                    record.merge_receipt(status.clone());
                    DeliveryState::Accepted
                }
                Err(Error::Uncertain(_) | Error::Disconnected(_) | Error::Io(_)) | Ok(_) => {
                    DeliveryState::Uncertain
                }
                Err(_) => DeliveryState::Rejected,
            };
            record.complete(state);
        }
        self.finished = true;
    }
}

impl Drop for Submission {
    fn drop(&mut self) {
        if !self.finished {
            if let Some(record) = self.inputs.records.lock().unwrap().get_mut(&self.id) {
                record.complete(DeliveryState::Uncertain);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn receipt() -> terminal_engine::InputReceipt {
        terminal_engine::InputReceipt {
            session_id: serde_json::from_value(serde_json::json!(Uuid::nil())).unwrap(),
            start: 4,
            end: 12,
        }
    }

    fn accepted(
        receipt: terminal_engine::InputReceipt,
        delivered_bytes: u64,
        state: InputDeliveryState,
    ) -> InputStatus {
        InputStatus::Accepted {
            receipt,
            delivery: terminal_engine::InputDelivery {
                accepted_bytes: receipt.end - receipt.start,
                delivered_bytes,
                state,
            },
        }
    }

    #[test]
    fn receipt_progress_and_terminal_states_survive_every_lookup_order() {
        let receipt = receipt();
        for (terminal, delivered_bytes) in [
            (InputDeliveryState::Closed, 6),
            (InputDeliveryState::Delivered, 8),
        ] {
            let updates = [
                accepted(receipt, 2, InputDeliveryState::Pending),
                accepted(receipt, 6, InputDeliveryState::Pending),
                accepted(receipt, delivered_bytes, terminal),
            ];
            for order in [
                [0, 1, 2],
                [0, 2, 1],
                [1, 0, 2],
                [1, 2, 0],
                [2, 0, 1],
                [2, 1, 0],
            ] {
                let inputs = Arc::new(Inputs::new(1));
                let id = Uuid::nil();
                drop(inputs.begin(id).unwrap());
                let mut progress = 0;
                let mut terminal_seen = false;
                for index in order {
                    inputs.reconcile(id, updates[index].clone());
                    inputs.reconcile(id, InputStatus::Unknown);
                    progress = progress.max([2, 6, delivered_bytes][index]);
                    terminal_seen |= index == 2;
                    let evidence = inputs.snapshot().pop().unwrap();
                    assert_eq!(evidence.state, DeliveryState::Accepted);
                    let Some(InputStatus::Accepted {
                        receipt: actual,
                        delivery,
                    }) = evidence.receipt
                    else {
                        panic!("accepted receipt was erased");
                    };
                    assert_eq!(actual, receipt);
                    assert_eq!(delivery.accepted_bytes, 8);
                    assert_eq!(delivery.delivered_bytes, progress);
                    assert_eq!(
                        delivery.state,
                        if terminal_seen {
                            terminal
                        } else {
                            InputDeliveryState::Pending
                        }
                    );
                    assert_eq!(inputs.unresolved().is_empty(), terminal_seen);
                }
            }
        }
    }

    #[test]
    fn overlapping_lookups_survive_submission_completion_or_cancellation() {
        let receipt = receipt();
        for outcome in [
            Some(Ok(Response::Input(accepted(
                receipt,
                2,
                InputDeliveryState::Pending,
            )))),
            Some(Err(Error::Uncertain("lost response".into()))),
            Some(Err(Error::Denied)),
            None,
        ] {
            let inputs = Arc::new(Inputs::new(1));
            let id = Uuid::nil();
            let submission = inputs.begin(id).unwrap();
            inputs.reconcile(id, accepted(receipt, 8, InputDeliveryState::Delivered));
            inputs.reconcile(id, accepted(receipt, 6, InputDeliveryState::Pending));
            inputs.reconcile(id, InputStatus::Unknown);
            assert_eq!(inputs.snapshot()[0].state, DeliveryState::Pending);
            assert!(inputs.unresolved().is_empty());
            assert!(matches!(inputs.forget(id), Err(Error::Busy)));
            assert!(matches!(inputs.begin(Uuid::from_u128(1)), Err(Error::Busy)));
            match outcome {
                Some(result) => submission.finish(&result),
                None => drop(submission),
            }
            let evidence = inputs.snapshot().pop().unwrap();
            assert_eq!(evidence.state, DeliveryState::Accepted);
            assert!(matches!(
                evidence.receipt,
                Some(InputStatus::Accepted { delivery, .. })
                    if delivery.state == InputDeliveryState::Delivered
                        && delivery.delivered_bytes == 8
            ));
            assert!(inputs.unresolved().is_empty());
            assert!(inputs.forget(id).unwrap());
        }
    }

    #[test]
    fn unknown_lookup_does_not_reopen_a_rejected_submission() {
        let inputs = Arc::new(Inputs::new(1));
        let id = Uuid::nil();
        inputs.begin(id).unwrap().finish(&Err(Error::Denied));
        inputs.reconcile(id, InputStatus::Unknown);
        assert_eq!(inputs.snapshot()[0].state, DeliveryState::Rejected);
        assert!(inputs.unresolved().is_empty());
    }

    #[test]
    fn cancellation_retains_every_uuid_and_unknown_never_rejects() {
        let inputs = Arc::new(Inputs::new(2));
        let first = Uuid::new_v4();
        let second = Uuid::new_v4();
        let first_submission = inputs.begin(first).unwrap();
        let second_submission = inputs.begin(second).unwrap();
        inputs.reconcile(first, InputStatus::Unknown);
        assert!(matches!(inputs.forget(first), Err(Error::Busy)));
        assert!(matches!(inputs.begin(Uuid::new_v4()), Err(Error::Busy)));
        drop((first_submission, second_submission));
        let mut unresolved = inputs.unresolved();
        unresolved.sort();
        let mut expected = vec![first, second];
        expected.sort();
        assert_eq!(unresolved, expected);
        inputs.reconcile(first, InputStatus::Unknown);
        assert_eq!(
            inputs
                .snapshot()
                .into_iter()
                .find(|record| record.id == first)
                .unwrap()
                .state,
            DeliveryState::Uncertain
        );
        assert!(matches!(inputs.begin(first), Err(Error::Invalid(_))));
        assert!(inputs.forget(second).unwrap());
        assert!(inputs.begin(Uuid::new_v4()).is_ok());
    }
}
