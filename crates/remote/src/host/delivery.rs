use super::*;
use crate::delivery::{Evidence, Record, Recovery, Reservation, State, Store};

const CAPACITY: usize = 128;

enum Job {
    Reserve {
        call: Call,
        handle: Attachment,
        writer: WriterLease,
        record: Record,
        reservation: Reservation,
    },
    Lookup {
        call: Call,
        handle: Attachment,
        id: Uuid,
    },
    Update {
        record: Record,
        _reservation: Option<Reservation>,
    },
    Recovery(Recovery),
    Cancel(Record),
}
enum Completion {
    Reserve {
        call: Call,
        handle: Attachment,
        writer: WriterLease,
        record: Record,
        existing: Result<Option<Record>>,
        reservation: Reservation,
    },
    Lookup {
        call: Call,
        handle: Attachment,
        record: Result<Option<Record>>,
    },
    Update(Result<()>),
}

pub(super) struct Delivery {
    store: Store,
    sender: mpsc::SyncSender<Job>,
    receiver: mpsc::Receiver<Completion>,
    in_flight: usize,
    failure: Option<String>,
    process: Uuid,
    worker: Option<std::thread::JoinHandle<()>>,
    pub(super) pending: HashMap<InputKey, Reservation>,
    recoveries: HashMap<Uuid, Recovery>,
}

impl Delivery {
    pub(super) fn new(store: Store, wake: OwnerWake) -> Result<Self> {
        let (sender, receive) = mpsc::sync_channel(CAPACITY);
        let (complete, receiver) = mpsc::sync_channel(CAPACITY);
        let worker_store = store.clone();
        let process = Uuid::new_v4();
        let worker = std::thread::Builder::new()
            .name("terminal-delivery-journal".into())
            .spawn(move || {
                while let Ok(job) = receive.recv() {
                    let completion = match job {
                        Job::Reserve {
                            call,
                            handle,
                            writer,
                            record,
                            reservation,
                        } => {
                            let existing = if call.reply.is_closed() {
                                Err(Error::Disconnected(
                                    "input call cancelled before reservation".into(),
                                ))
                            } else {
                                worker_store.reserve(&record)
                            };
                            Completion::Reserve {
                                call,
                                handle,
                                writer,
                                record,
                                existing,
                                reservation,
                            }
                        }
                        Job::Lookup { call, handle, id } => {
                            let record = worker_store.record(call.peer, id);
                            Completion::Lookup {
                                call,
                                handle,
                                record,
                            }
                        }
                        Job::Update {
                            record,
                            _reservation,
                        } => Completion::Update(worker_store.update(&record)),
                        Job::Recovery(recovery) => {
                            Completion::Update(worker_store.update_recovery(process, &recovery))
                        }
                        Job::Cancel(record) => Completion::Update(worker_store.cancel(&record)),
                    };
                    let failure = match &completion {
                        Completion::Reserve {
                            existing: Err(Error::Busy | Error::Disconnected(_)),
                            ..
                        } => None,
                        Completion::Reserve {
                            existing: Err(error),
                            ..
                        }
                        | Completion::Lookup {
                            record: Err(error), ..
                        }
                        | Completion::Update(Err(error)) => Some(error.to_string()),
                        _ => None,
                    };
                    worker_store.completed(failure);
                    // Drain queued writes even after host shutdown drops the receiver.
                    if let Err(error) = complete.send(completion)
                        && let Completion::Reserve {
                            record,
                            existing: Ok(None),
                            ..
                        } = error.0
                        && let Err(error) = worker_store.cancel(&record)
                    {
                        worker_store.failed(error.to_string());
                    }
                    wake.wake();
                }
            })?;
        Ok(Self {
            store,
            sender,
            receiver,
            in_flight: 0,
            failure: None,
            process,
            worker: Some(worker),
            pending: HashMap::new(),
            recoveries: HashMap::new(),
        })
    }

    fn send(&mut self, job: Job) -> std::result::Result<(), (Error, Job)> {
        if let Some(failure) = &self.failure {
            return Err((Error::Uncertain(failure.clone()), job));
        }
        if self.in_flight == CAPACITY {
            return Err((Error::Busy, job));
        }
        self.store.queued();
        if let Err(error) = self.sender.try_send(job) {
            self.store.completed(None);
            return Err(match error {
                mpsc::TrySendError::Full(job) => (Error::Busy, job),
                mpsc::TrySendError::Disconnected(job) => {
                    (Error::Disconnected("delivery worker stopped".into()), job)
                }
            });
        }
        self.in_flight += 1;
        Ok(())
    }
}

impl Drop for Delivery {
    fn drop(&mut self) {
        // Shutdown only: all journal I/O stays on the worker, and reopening the file
        // after host drop cannot race an orphaned database handle.
        while let Ok(completion) = self.receiver.try_recv() {
            if let Completion::Reserve {
                record,
                existing: Ok(None),
                ..
            } = completion
            {
                self.store.queued();
                if self.sender.send(Job::Cancel(record)).is_err() {
                    self.store.completed(None);
                }
            }
        }
        let (_, replacement_receiver) = mpsc::sync_channel(CAPACITY);
        self.receiver = replacement_receiver;
        let (replacement, _) = mpsc::sync_channel(CAPACITY);
        drop(std::mem::replace(&mut self.sender, replacement));
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl<S> HostOwner<S> {
    pub(super) fn enable_delivery(&mut self, store: Store, wake: OwnerWake) -> Result<()> {
        self.delivery = Some(Delivery::new(store, wake)?);
        Ok(())
    }
}

impl<S: HostedSessions> HostOwner<S> {
    /// Reserve before admission. The worker holds only a bounded in-memory call.
    pub(super) fn journal_request(&mut self, call: Call) -> Option<Call> {
        if self.delivery.is_none() {
            return Some(call);
        }
        let request = match &call.request {
            HostRequest::Remote(request) => request,
            _ => return Some(call),
        };
        if !matches!(
            request,
            Request::Input { .. } | Request::Key { .. } | Request::Receipt { .. }
        ) {
            return Some(call);
        }
        let prepare = (|| {
            if !call.access.write {
                return Err(Error::Denied);
            }
            let handle = self.attached(call.connection)?;
            let session = handle.session_id();
            let id = match request {
                Request::Receipt { id } | Request::Input { id, .. } | Request::Key { id, .. } => {
                    *id
                }
                _ => unreachable!(),
            };
            // A live ledger entry already has a durable reservation.
            if let Some(input) = self.ledger.peek(&(call.peer, session, id)) {
                if let Some(record) = &input.durable
                    && self.generations.get(&session) != Some(&record.evidence.share_generation)
                {
                    return Err(Error::Uncertain("input identifier belongs to a previous share generation; inspect owner delivery evidence".into()));
                }
                return Ok(None);
            }
            if matches!(request, Request::Receipt { .. }) {
                return Ok(Some((handle, None)));
            }
            self.writer(call.connection, call.access)?;
            let (_, fingerprint) = self.input_fingerprint(request)?;
            let delivery = self.delivery.as_ref().unwrap();
            let record = Record {
                evidence: Evidence {
                    peer: call.peer,
                    id,
                    process_generation: delivery.process,
                    session,
                    share_generation: self.generations[&session],
                    created_at_millis: crate::delivery::now_millis(),
                    state: State::Pending,
                    recovery: self.delivery_recovery(session),
                },
                fingerprint: *fingerprint.as_bytes(),
            };
            Ok(Some((handle, Some(record))))
        })();
        let job = match prepare {
            Ok(None) => return Some(call),
            Ok(Some((handle, Some(record)))) => {
                let writer = self.connections[&call.connection].writer.unwrap();
                let reservation = self
                    .delivery
                    .as_ref()
                    .unwrap()
                    .store
                    .pin(call.peer, record.evidence.id);
                Job::Reserve {
                    call,
                    handle,
                    writer,
                    record,
                    reservation,
                }
            }
            Ok(Some((handle, None))) => {
                let HostRequest::Remote(Request::Receipt { id }) = &call.request else {
                    unreachable!()
                };
                let id = *id;
                Job::Lookup { call, handle, id }
            }
            Err(error) => {
                let _ = call.reply.send(Err(error));
                return None;
            }
        };
        if let Err((error, job)) = self.delivery.as_mut().unwrap().send(job) {
            let call = match job {
                Job::Reserve { call, .. } | Job::Lookup { call, .. } => call,
                _ => unreachable!(),
            };
            let _ = call.reply.send(Err(error));
        }
        None
    }

    pub(super) fn drain_delivery(&mut self) {
        for _ in 0..CAPACITY {
            let Some(delivery) = &mut self.delivery else {
                return;
            };
            let completion = match delivery.receiver.try_recv() {
                Ok(completion) => completion,
                Err(_) => break,
            };
            delivery.in_flight -= 1;
            match completion {
                Completion::Reserve {
                    mut call,
                    handle,
                    writer,
                    record,
                    existing,
                    reservation,
                } => {
                    let fresh = matches!(&existing, Ok(None));
                    let validation = if call.reply.is_closed() {
                        Err(Error::Disconnected("input call cancelled".into()))
                    } else {
                        self.attached(call.connection).and_then(|current| {
                            if current != handle {
                                Err(invalid("attachment changed during journal reservation"))
                            } else {
                                Ok(())
                            }
                        })
                    };
                    if let Err(error) = validation {
                        if fresh {
                            self.cancel_reservation(record);
                        }
                        let _ = call.reply.send(Err(error));
                        continue;
                    }
                    let result = match existing {
                        Err(error) => Err(error),
                        Ok(Some(existing)) => self.restore_delivery(
                            &call,
                            handle.session_id(),
                            &record.fingerprint,
                            existing,
                        ),
                        Ok(None) => {
                            let authorized =
                                self.writer(call.connection, call.access).and_then(|_| {
                                    if self.connections[&call.connection].writer == Some(writer) {
                                        Ok(())
                                    } else {
                                        Err(invalid(
                                            "writer lease changed during journal reservation",
                                        ))
                                    }
                                });
                            if let Err(error) = authorized {
                                self.cancel_reservation(record);
                                Err(error)
                            } else {
                                let key = (call.peer, handle.session_id(), record.evidence.id);
                                let result = self.dispatch(&mut call);
                                if let Some(input) = self.ledger.peek_mut(&key) {
                                    input.durable = Some(record);
                                    self.delivery
                                        .as_mut()
                                        .unwrap()
                                        .pending
                                        .insert(key, reservation);
                                } else {
                                    // No ledger entry means validation or key-size rejection
                                    // happened before transport admission.
                                    self.cancel_reservation(record);
                                }
                                self.persist_deliveries();
                                result
                            }
                        }
                    };
                    let _ = call.reply.send(result);
                }
                Completion::Lookup {
                    call,
                    handle,
                    record,
                } => {
                    if call.reply.is_closed() {
                        continue;
                    }
                    let result = (|| {
                        if self.attached(call.connection)? != handle {
                            return Err(invalid("attachment changed during journal lookup"));
                        }
                        match record? {
                            Some(record) => {
                                let fingerprint = record.fingerprint;
                                self.restore_delivery(
                                    &call,
                                    handle.session_id(),
                                    &fingerprint,
                                    record,
                                )
                            }
                            None => Ok(Reply::Response(Response::Input(InputStatus::Unknown))),
                        }
                    })();
                    let _ = call.reply.send(result);
                }
                Completion::Update(Err(error)) => {
                    self.delivery.as_mut().unwrap().failure = Some(error.to_string());
                }
                Completion::Update(Ok(())) => {}
            }
        }
    }

    fn cancel_reservation(&mut self, record: Record) {
        if let Err((error, _)) = self.delivery.as_mut().unwrap().send(Job::Cancel(record)) {
            self.delivery
                .as_ref()
                .unwrap()
                .store
                .failed(error.to_string());
        }
    }

    fn restore_delivery(
        &mut self,
        call: &Call,
        session: SessionId,
        fingerprint: &[u8; 32],
        record: Record,
    ) -> Result<Reply> {
        // Check identity before comparing a fingerprint made with this process's secret.
        if record.evidence.session != session
            || record.evidence.process_generation != self.delivery.as_ref().unwrap().process
            || self.generations.get(&session) != Some(&record.evidence.share_generation)
        {
            return Err(Error::Uncertain("input identifier belongs to a previous session or process generation; inspect owner delivery evidence".into()));
        }
        if record.fingerprint != *fingerprint {
            return Err(invalid("input identifier already names different input"));
        }
        if let Some(input) = self.ledger.peek(&(call.peer, session, record.evidence.id)) {
            return Ok(Reply::Response(Response::Input(
                self.input_status(session, input)?,
            )));
        }
        let receipt = match &record.evidence.state {
            State::Accepted { receipt, .. } => *receipt,
            State::Pending | State::Uncertain => {
                return Err(Error::Uncertain(
                    "durable input reservation has no confirmed admission; do not resend".into(),
                ));
            }
        };
        self.make_input_room()?;
        let key = (call.peer, session, record.evidence.id);
        if matches!(
            record.evidence.state,
            State::Accepted {
                delivery: terminal_engine::InputDelivery {
                    state: terminal_engine::InputDeliveryState::Pending,
                    ..
                },
                ..
            }
        ) {
            let delivery = self.delivery.as_mut().unwrap();
            delivery
                .pending
                .insert(key, delivery.store.pin(call.peer, record.evidence.id));
        }
        let input = InputRecord {
            fingerprint: blake3::Hash::from(record.fingerprint),
            result: Ok(receipt),
            durable: Some(record),
        };
        let status = self.input_status(session, &input)?;
        self.ledger.put(
            (
                call.peer,
                session,
                input.durable.as_ref().unwrap().evidence.id,
            ),
            input,
        );
        self.persist_deliveries();
        Ok(Reply::Response(Response::Input(status)))
    }

    fn delivery_recovery(&self, session: SessionId) -> Option<Recovery> {
        let journal = self.attachments.state(session)?.borrow();
        Some(Recovery {
            cursor: Cursor {
                session,
                sequence: journal.sequence,
            },
            share_generation: *self.generations.get(&session)?,
            checkpoint: journal.checkpoint.clone(),
        })
    }

    pub(super) fn queue_delivery_recovery(&mut self, session: SessionId) -> Result<()> {
        if let Some(recovery) = self.delivery_recovery(session) {
            let delivery = self.delivery.as_mut().unwrap();
            if delivery.recoveries.len() == CAPACITY
                && !delivery.recoveries.contains_key(&recovery.share_generation)
            {
                return Err(Error::Busy);
            }
            delivery
                .recoveries
                .insert(recovery.share_generation, recovery);
        }
        Ok(())
    }

    pub(super) fn persist_deliveries(&mut self) {
        let Some(delivery) = &self.delivery else {
            return;
        };
        // Only unsettled inputs need observation. Settled evidence is never scanned.
        let available = (CAPACITY / 2).saturating_sub(delivery.in_flight);
        if available == 0 {
            return;
        }
        let mut updates = Vec::new();
        for key in delivery.pending.keys() {
            let input = self
                .ledger
                .peek(key)
                .expect("pending input remains in ledger");
            let record = input.durable.as_ref().unwrap();
            let state = match self.input_status(key.1, input) {
                Ok(InputStatus::Accepted { receipt, delivery }) => {
                    State::Accepted { receipt, delivery }
                }
                _ => State::Uncertain,
            };
            if record.evidence.state == state {
                continue;
            }
            let settled = !matches!(
                &state,
                State::Pending
                    | State::Accepted {
                        delivery: terminal_engine::InputDelivery {
                            state: terminal_engine::InputDeliveryState::Pending,
                            ..
                        },
                        ..
                    }
            );
            let mut record = record.clone();
            record.evidence.state = state;
            updates.push((*key, record, settled));
            if updates.len() == available {
                break;
            }
        }
        let mut sent = 0;
        for (key, record, settled) in updates {
            let delivery = self.delivery.as_mut().unwrap();
            let reservation = if settled {
                delivery.pending.remove(&key)
            } else {
                None
            };
            if let Err((_, job)) = delivery.send(Job::Update {
                record: record.clone(),
                _reservation: reservation,
            }) {
                if let Job::Update {
                    _reservation: Some(reservation),
                    ..
                } = job
                {
                    delivery.pending.insert(key, reservation);
                }
                break;
            }
            self.ledger.peek_mut(&key).unwrap().durable = Some(record);
            sent += 1;
        }
        let delivery = self.delivery.as_mut().unwrap();
        while sent < available {
            let Some(generation) = delivery.recoveries.keys().next().copied() else {
                break;
            };
            let recovery = delivery.recoveries.remove(&generation).unwrap();
            if let Err((_, Job::Recovery(recovery))) = delivery.send(Job::Recovery(recovery)) {
                delivery.recoveries.insert(generation, recovery);
                break;
            }
            sent += 1;
        }
    }
}

#[cfg(test)]
mod tests;
