use super::{
    BindingError, Event, EventListener, Observation, Reply, Result, WaitOperation, engine,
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
        self, Condition, Poll, RevisionGuard, Subscription,
        owner::{Handler, Owner, StartError},
    },
    stream,
};

pub(super) enum Request {
    Send(Vec<u8>, Reply<()>),
    SendConditional(Vec<u8>, RevisionGuard, Reply<()>),
    Observe(Reply<Observation>),
    Resize(u32, u32, Reply<()>),
    WaitText(String, u32, Reply<Arc<WaitOperation>>),
    WaitExit(u32, Reply<Arc<WaitOperation>>),
    Revision(Reply<u64>),
}

struct Pending {
    wait: Subscription,
    result: Reply<Observation>,
}

fn observation(scheduler: &Scheduler, id: SessionId) -> Result<Observation> {
    let session = scheduler.session(id).ok_or(BindingError::Closed)?;
    automation::Observation::capture(session)
        .map_err(wait_error)
        .and_then(|value| convert_observation(value, session.activity_revisions()))
}

fn convert_observation(
    value: automation::Observation,
    revisions: (u64, u64),
) -> Result<Observation> {
    Ok(Observation {
        text: value.visible_text,
        revision: value.session.revision,
        columns: value.session.columns,
        rows: value.session.rows,
        alive: value.session.alive,
        output_drained: value.output_drained,
        exit_code: value.session.exit_code,
        intelligence_json: serde_json::to_string(&value.intelligence).map_err(engine)?,
        output_revision: revisions.0,
        signal_revision: revisions.1,
        synchronized_output: value.synchronization.active,
        synchronization_epoch: value.synchronization.epoch,
    })
}

fn start_wait(
    scheduler: &Scheduler,
    id: SessionId,
    pending: &mut Option<Pending>,
    condition: Condition,
    timeout_ms: u32,
) -> Result<Arc<WaitOperation>> {
    if pending.is_some() {
        return Err(BindingError::Busy);
    }
    let wait = Subscription::new(
        scheduler,
        id,
        condition,
        Duration::from_millis(timeout_ms.into()),
    )
    .map_err(wait_error)?;
    let (result, receiver) = mpsc::sync_channel(1);
    let operation = Arc::new(WaitOperation {
        cancel: wait.cancellation_handle(),
        result: Mutex::new(receiver),
        owner: thread::current().id(),
    });
    *pending = Some(Pending { wait, result });
    Ok(operation)
}

fn wait_error(error: automation::Error) -> BindingError {
    match error {
        automation::Error::Cancelled => BindingError::Cancelled,
        automation::Error::TimedOut => BindingError::TimedOut,
        other => engine(other),
    }
}

pub(super) fn start(
    program: String,
    arguments: Vec<String>,
    columns: u32,
    rows: u32,
    listener: Option<Box<dyn EventListener>>,
) -> Result<Owner<Request>> {
    Owner::spawn("terminal-binding-owner", move || {
        // Construct and destroy all !Send terminal state on this thread.
        let mut scheduler = Scheduler::default();
        let mut command = Command::new(program);
        command.args(arguments);
        let id = scheduler
            .spawn_command(
                SessionOptions {
                    columns,
                    rows,
                    shell_integration: false,
                    ..SessionOptions::default()
                },
                command,
            )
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
        })
    })
    .map_err(|error| match error {
        StartError::Initialize(error) => error,
        other => engine(other),
    })
}

struct BindingOwner {
    scheduler: Scheduler,
    id: SessionId,
    pending: Option<Pending>,
}

impl Handler for BindingOwner {
    type Request = Request;

    fn scheduler(&mut self) -> &mut Scheduler {
        &mut self.scheduler
    }

    fn request(&mut self, request: Request) {
        let Self {
            scheduler,
            id,
            pending,
        } = self;
        let id = *id;
        match request {
            Request::Send(bytes, reply) => {
                let result = scheduler
                    .with_session(id, |session| session.send(&bytes))
                    .unwrap()
                    .1
                    .map_err(engine);
                let _ = reply.send(result);
            }
            Request::SendConditional(bytes, guard, reply) => {
                let result = automation::conditional_action(scheduler, id, guard, |session| {
                    session.send(&bytes)
                })
                .map_err(wait_error);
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
            Request::WaitText(text, timeout, reply) => {
                let result = start_wait(
                    scheduler,
                    id,
                    pending,
                    Condition::VisibleText(text),
                    timeout,
                );
                let _ = reply.send(result);
            }
            Request::WaitExit(timeout, reply) => {
                let result = start_wait(scheduler, id, pending, Condition::Exited, timeout);
                let _ = reply.send(result);
            }
            Request::Revision(reply) => {
                let _ = reply.send(Ok(scheduler.session(id).unwrap().revision()));
            }
        }
    }

    fn poll(&mut self, updates: &[SessionUpdate]) -> Option<Instant> {
        let mut deadline = None;
        if let Some(active) = &mut self.pending {
            let result = match active.wait.poll_updates(&self.scheduler, updates) {
                Ok(Poll::Matched(value)) => Some(convert_observation(
                    value,
                    self.scheduler
                        .session(self.id)
                        .unwrap()
                        .activity_revisions(),
                )),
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
