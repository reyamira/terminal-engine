use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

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
                    || matches!(
                        &record.receipt, Some(InputStatus::Accepted { delivery, .. })
                        if delivery.state == terminal_engine::InputDeliveryState::Pending
                    )
            })
            .map(|record| record.id)
            .collect()
    }

    pub(super) fn reconcile(&self, id: Uuid, status: InputStatus) {
        if let Some(record) = self.records.lock().unwrap().get_mut(&id) {
            // A simultaneous lookup must not release a submission's reservation.
            if record.state == DeliveryState::Pending {
                return;
            }
            // Unknown evidence cannot erase an acknowledged input. Accepted
            // receipts can refresh delivery progress after initial admission.
            match status {
                InputStatus::Accepted { .. } => {
                    record.state = DeliveryState::Accepted;
                    record.receipt = Some(status);
                }
                InputStatus::Unknown if record.state != DeliveryState::Accepted => {
                    record.state = DeliveryState::Uncertain;
                    record.receipt = Some(status);
                }
                InputStatus::Unknown => {}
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
            match result {
                Ok(Response::Input(status @ InputStatus::Accepted { .. })) => {
                    record.state = DeliveryState::Accepted;
                    record.receipt = Some(status.clone());
                }
                Err(Error::Uncertain(_) | Error::Disconnected(_) | Error::Io(_)) | Ok(_) => {
                    record.state = DeliveryState::Uncertain
                }
                Err(_) => record.state = DeliveryState::Rejected,
            }
        }
        self.finished = true;
    }
}

impl Drop for Submission {
    fn drop(&mut self) {
        if !self.finished {
            if let Some(record) = self.inputs.records.lock().unwrap().get_mut(&self.id) {
                record.state = DeliveryState::Uncertain;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
