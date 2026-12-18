use super::{
    BindingError, Event, EventListener, InputReceipt, Observation, Receipts, Reply, Result,
    SpawnOptions, WaitOperation, engine, internal,
};
use std::{
    process::Command,
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};
use terminal_engine::{
    Scheduler, SessionId, SessionOptions, SessionUpdate,
    automation::{
        self, Condition, Poll, RevisionGuard, Sequence, Subscription,
        owner::{Handler, Owner, StartError},
    },
    stream,
};

pub(super) enum Request {
    Send(Vec<u8>, Option<RevisionGuard>, Reply<Arc<InputReceipt>>),
    Key(
        terminal_engine::KeyInput,
        Option<RevisionGuard>,
        Reply<Arc<InputReceipt>>,
    ),
    Read(
        terminal_engine::ReadScope,
        terminal_engine::ReadFormat,
        Reply<String>,
    ),
    Diagnostics(Reply<serde_json::Value>),
    TimelineCapacity(u32, Reply<u32>),
    Timeline(u64, Reply<String>),
    Paste(Vec<u8>, Option<RevisionGuard>, Reply<()>),
    Focus(bool, Reply<()>),
    Delivery(
        terminal_engine::InputReceipt,
        Reply<terminal_engine::InputDelivery>,
    ),
    Observe(Reply<Observation>),
    Resize(u32, u32, Reply<()>),
    Wait(Condition, u32, Reply<Arc<WaitOperation>>),
    Interact(
        Vec<u8>,
        Condition,
        u32,
        Option<RevisionGuard>,
        Reply<Arc<WaitOperation>>,
    ),
    Revision(Reply<u64>),
    Local(super::local::Request),
}

enum Operation {
    Wait(Subscription),
    Interact(Sequence),
}

struct Pending {
    operation: Operation,
    result: Reply<Observation>,
    receipts: Receipts,
}

fn observation(scheduler: &Scheduler, id: SessionId) -> Result<Observation> {
    let session = scheduler.session(id).ok_or(BindingError::Closed)?;
    automation::Observation::capture(session)
        .map_err(wait_error)
        .map(convert_observation)
}

pub(super) fn convert_observation(value: automation::Observation) -> Observation {
    Observation {
        session_id: value.session.id.to_string(),
        text: value.visible_text,
        revision: value.revisions.frame.unwrap(),
        columns: value.session.columns,
        rows: value.session.rows,
        alive: value.session.alive,
        output_drained: value.output_drained,
        exit_code: value.session.exit_code,
        intelligence: value.intelligence,
        output_revision: value.revisions.output.unwrap(),
        signal_revision: value.revisions.signal.unwrap(),
        synchronized_output: value.synchronization.active,
        synchronization_epoch: value.synchronization.epoch,
    }
}

fn start_wait(
    scheduler: &Scheduler,
    id: SessionId,
    pending: &mut Option<Pending>,
    condition: Condition,
    timeout_ms: u32,
    input: Option<(Vec<u8>, Option<RevisionGuard>)>,
) -> Result<Arc<WaitOperation>> {
    if pending.is_some() {
        return Err(BindingError::Busy);
    }
    let timeout = Duration::from_millis(timeout_ms.into());
    let (operation, cancel) = if let Some((bytes, guard)) = input {
        let mut sequence = Sequence::new(scheduler, id, timeout)
            .map_err(wait_error)?
            .send(bytes)
            .expect(condition);
        if let Some(guard) = guard {
            sequence = sequence.with_guard(guard);
        }
        let cancel = sequence.cancellation_handle();
        (Operation::Interact(sequence), cancel)
    } else {
        let wait = Subscription::new(scheduler, id, condition, timeout).map_err(wait_error)?;
        let cancel = wait.cancellation_handle();
        (Operation::Wait(wait), cancel)
    };
    let (result, receiver) = mpsc::sync_channel(1);
    let receipts = Arc::new(Mutex::new(Vec::new()));
    let handle = Arc::new(WaitOperation {
        cancel,
        result: Mutex::new(Some(receiver)),
        receipts: receipts.clone(),
        owner: thread::current().id(),
    });
    *pending = Some(Pending {
        operation,
        result,
        receipts,
    });
    Ok(handle)
}

fn wait_error(error: automation::Error) -> BindingError {
    match error {
        automation::Error::MissingSession(_) => BindingError::Closed,
        automation::Error::Cancelled => BindingError::Cancelled,
        automation::Error::TimedOut => BindingError::TimedOut,
        automation::Error::AlreadyCompleted => BindingError::AlreadyCompleted,
        automation::Error::DeadlineOverflow => BindingError::DeadlineOverflow,
        automation::Error::PendingOutput => BindingError::PendingOutput,
        automation::Error::InputExceedsBudget { limit } => BindingError::InputExceedsBudget {
            limit: limit as u64,
        },
        automation::Error::StaleRevision { expected, actual } => {
            BindingError::StaleRevision { expected, actual }
        }
        automation::Error::SignalGap {
            after_revision,
            oldest_revision,
        } => BindingError::SignalGap {
            after_revision,
            oldest_revision,
        },
        automation::Error::EventGap {
            cursor,
            oldest_sequence,
        } => BindingError::EventGap {
            cursor,
            oldest_sequence,
        },
        automation::Error::Session(error) | automation::Error::Driver(error) => engine(error),
        error => internal(format!("unsupported automation error: {error}")),
    }
}

pub(super) fn start(
    options: SpawnOptions,
    listener: Option<Box<dyn EventListener>>,
) -> Result<Owner<Request>> {
    Owner::spawn("terminal-binding-owner", move || {
        // Construct and destroy all !Send terminal state on this thread.
        let mut scheduler = Scheduler::default();
        let mut command = Command::new(options.program);
        command.args(options.arguments);
        if let Some(directory) = options.working_directory {
            command.current_dir(directory);
        }
        if !options.inherit_environment {
            command.env_clear();
        }
        command.envs(options.environment);
        let mut session_options = SessionOptions::default();
        session_options.columns = options.columns;
        session_options.rows = options.rows;
        session_options.shell_integration = false;
        let id = scheduler
            .spawn_command(session_options, command)
            .map_err(engine)?;
        if let Some(listener) = listener {
            scheduler
                .with_session(id, |session| {
                    session.start_stream(
                        stream::Options::default(),
                        move |event: stream::Event<'_>| {
                            let data = match event.data {
                                stream::Data::Output(bytes) => Event::Output {
                                    bytes: bytes.to_vec(),
                                },
                                stream::Data::Resize(size) => Event::Resize {
                                    columns: size.columns.into(),
                                    rows: size.rows.into(),
                                },
                                stream::Data::Exit(exit) => Event::Exit {
                                    code: exit.exit_code(),
                                },
                                stream::Data::Drained => Event::Drained,
                                _ => return Ok(()),
                            };
                            listener.on_event(event.sequence, data);
                            Ok(())
                        },
                    )
                })
                .unwrap()
                .1
                .map_err(engine)?;
        }
        Ok(BindingOwner {
            scheduler,
            id,
            pending: None,
            local: super::local::State::default(),
        })
    })
    .map_err(|error| match error {
        StartError::Initialize(error) => error,
        other => internal(other),
    })
}

struct BindingOwner {
    scheduler: Scheduler,
    id: SessionId,
    pending: Option<Pending>,
    local: super::local::State,
}

impl Handler for BindingOwner {
    type Request = Request;

    fn scheduler(&mut self) -> &mut Scheduler {
        &mut self.scheduler
    }

    fn request(&mut self, request: Request) {
        self.local.cleanup(&mut self.scheduler, self.id);
        let Self {
            scheduler,
            id,
            pending,
            local,
        } = self;
        let id = *id;
        match request {
            Request::Local(request) => local.request(scheduler, id, request),
            Request::Key(event, guard, reply) => {
                let action = |session: &mut terminal_engine::Session| {
                    session
                        .keyboard_with_receipt(event, usize::MAX)
                        .map(|receipt| {
                            receipt.expect("owned local transport always returns an input receipt")
                        })
                };
                let result = if let Some(guard) = guard {
                    automation::conditional_action(scheduler, id, guard, action).map_err(wait_error)
                } else {
                    scheduler
                        .with_session(id, action)
                        .ok_or(BindingError::Closed)
                        .and_then(|(_, result)| result.map_err(engine))
                };
                let _ = reply.send(result.map(|native| Arc::new(InputReceipt { native })));
            }
            Request::Read(scope, format, reply) => {
                let result = scheduler
                    .session(id)
                    .ok_or(BindingError::Closed)
                    .and_then(|session| session.read(scope, format).map_err(engine));
                let _ = reply.send(result);
            }
            Request::Diagnostics(reply) => {
                let result = scheduler.session(id).ok_or(BindingError::Closed)
                    .and_then(|session| {
                        Ok(serde_json::json!({
                            "scope": "local_session",
                            "session": serde_json::to_value(session.diagnostics()).map_err(internal)?,
                            "wait_active": pending.is_some(),
                        }))
                    });
                let _ = reply.send(result);
            }
            Request::TimelineCapacity(capacity, reply) => {
                let result = scheduler
                    .with_session(id, |session| {
                        session.set_semantic_timeline_capacity(capacity as usize);
                        session.semantic_timeline_capacity() as u32
                    })
                    .ok_or(BindingError::Closed)
                    .map(|(_, capacity)| capacity);
                let _ = reply.send(result);
            }
            Request::Timeline(after, reply) => {
                let result =
                    scheduler
                        .session(id)
                        .ok_or(BindingError::Closed)
                        .and_then(|session| {
                            serde_json::to_string(&session.semantic_timeline(after))
                                .map_err(internal)
                        });
                let _ = reply.send(result);
            }
            Request::Send(bytes, guard, reply) => {
                let result = if let Some(guard) = guard {
                    automation::conditional_action(scheduler, id, guard, |session| {
                        session.send_with_receipt(&bytes)
                    })
                    .map_err(wait_error)
                } else {
                    scheduler
                        .with_session(id, |session| session.send_with_receipt(&bytes))
                        .ok_or(BindingError::Closed)
                        .and_then(|(_, result)| result.map_err(engine))
                };
                let _ = reply.send(result.map(|native| Arc::new(InputReceipt { native })));
            }
            Request::Paste(bytes, guard, reply) => {
                let result = if let Some(guard) = guard {
                    automation::conditional_action(scheduler, id, guard, |session| {
                        session.paste(&bytes)
                    })
                    .map_err(wait_error)
                } else {
                    scheduler
                        .with_session(id, |session| session.paste(&bytes))
                        .ok_or(BindingError::Closed)
                        .and_then(|(_, result)| result.map_err(engine))
                };
                let _ = reply.send(result);
            }
            Request::Focus(focused, reply) => {
                let result = scheduler
                    .with_session(id, |session| session.focus(focused))
                    .ok_or(BindingError::Closed)
                    .and_then(|(_, result)| result.map_err(engine));
                let _ = reply.send(result);
            }
            Request::Delivery(receipt, reply) => {
                let result = scheduler
                    .session(id)
                    .ok_or(BindingError::Closed)
                    .and_then(|session| session.input_delivery(receipt).map_err(engine));
                let _ = reply.send(result);
            }
            Request::Observe(reply) => {
                let _ = reply.send(observation(scheduler, id));
            }
            Request::Resize(columns, rows, reply) => {
                let result = scheduler
                    .with_session(id, |session| session.resize(columns, rows, 10, 20))
                    .unwrap()
                    .1
                    .map_err(engine);
                let _ = reply.send(result);
            }
            Request::Wait(condition, timeout, reply) => {
                let result = start_wait(scheduler, id, pending, condition, timeout, None);
                let _ = reply.send(result);
            }
            Request::Interact(bytes, condition, timeout, guard, reply) => {
                let result = start_wait(
                    scheduler,
                    id,
                    pending,
                    condition,
                    timeout,
                    Some((bytes, guard)),
                );
                let _ = reply.send(result);
            }
            Request::Revision(reply) => {
                let _ = reply.send(Ok(scheduler.session(id).unwrap().revision()));
            }
        }
    }

    fn poll(&mut self, updates: &[SessionUpdate]) -> Option<Instant> {
        self.local.cleanup(&mut self.scheduler, self.id);
        let mut deadline = None;
        if let Some(active) = &mut self.pending {
            let polled = match &mut active.operation {
                Operation::Wait(wait) => wait.poll_updates(&self.scheduler, updates),
                Operation::Interact(sequence) => {
                    let result = sequence.poll_updates(&mut self.scheduler, updates);
                    let admitted = sequence.input_receipts();
                    let mut receipts = active.receipts.lock().unwrap();
                    let previous = receipts.len();
                    receipts.extend(
                        admitted[previous..]
                            .iter()
                            .map(|&native| Arc::new(InputReceipt { native })),
                    );
                    result
                }
            };
            let result = match polled {
                Ok(Poll::Matched(value)) => Some(Ok(convert_observation(value))),
                Ok(Poll::Pending { deadline: due }) => {
                    deadline = Some(due);
                    None
                }
                Err(error) => Some(Err(wait_error(error))),
            };
            if let Some(result) = result {
                let _ = self.pending.take().unwrap().result.send(result);
            }
        }
        deadline
    }

    fn stopped(&mut self) {
        if let Some(pending) = self.pending.take() {
            let _ = pending.result.send(Err(BindingError::Closed));
        }
    }
}
