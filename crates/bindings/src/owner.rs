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
    Scheduler, SchedulerWake, SessionId, SessionOptions,
    automation::{self, Condition, Poll, Wait},
    stream,
};

pub(super) enum Request {
    Send(Vec<u8>, Reply<()>),
    Observe(Reply<Observation>),
    Resize(u32, u32, Reply<()>),
    WaitText(String, u32, Reply<Arc<WaitOperation>>),
    WaitExit(u32, Reply<Arc<WaitOperation>>),
    Revision(Reply<u64>),
    Close(Reply<()>),
}

struct Pending {
    wait: Wait,
    result: Reply<Observation>,
}

fn observation(scheduler: &Scheduler, id: SessionId) -> Result<Observation> {
    let session = scheduler.session(id).ok_or(BindingError::Closed)?;
    automation::Observation::capture(session)
        .map(convert_observation)
        .map_err(wait_error)
}

fn convert_observation(value: automation::Observation) -> Observation {
    Observation {
        text: value.visible_text,
        revision: value.session.revision,
        columns: value.session.columns,
        rows: value.session.rows,
        alive: value.session.alive,
        output_drained: value.output_drained,
        exit_code: value.session.exit_code,
    }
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
    let wait = Wait::new(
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

pub(super) fn run(
    program: String,
    arguments: Vec<String>,
    columns: u32,
    rows: u32,
    listener: Option<Box<dyn EventListener>>,
    requests: mpsc::Receiver<Request>,
    ready: Reply<SchedulerWake>,
) {
    // Construct and destroy all !Send terminal state on this thread.
    let mut scheduler = Scheduler::default();
    let launched = (|| {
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
        Ok(id)
    })();
    let id = match launched {
        Ok(id) => id,
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };
    if ready.send(Ok(scheduler.wake_handle())).is_err() {
        return;
    }
    let mut pending: Option<Pending> = None;
    let mut close = None;
    loop {
        // Requests are published before wake; drain them before waiting again.
        loop {
            match requests.try_recv() {
                Ok(Request::Send(bytes, reply)) => {
                    let result = scheduler
                        .with_session(id, |session| session.send(&bytes))
                        .unwrap()
                        .1
                        .map_err(engine);
                    let _ = reply.send(result);
                }
                Ok(Request::Observe(reply)) => {
                    let _ = reply.send(observation(&scheduler, id));
                }
                Ok(Request::Resize(columns, rows, reply)) => {
                    let result = scheduler
                        .with_session(id, |session| session.resize(columns, rows, 10, 20))
                        .unwrap()
                        .1
                        .map_err(engine);
                    let _ = reply.send(result);
                }
                Ok(Request::WaitText(text, timeout, reply)) => {
                    let result = start_wait(
                        &scheduler,
                        id,
                        &mut pending,
                        Condition::VisibleText(text),
                        timeout,
                    );
                    let _ = reply.send(result);
                }
                Ok(Request::WaitExit(timeout, reply)) => {
                    let result =
                        start_wait(&scheduler, id, &mut pending, Condition::Exited, timeout);
                    let _ = reply.send(result);
                }
                Ok(Request::Revision(reply)) => {
                    let _ = reply.send(Ok(scheduler.session(id).unwrap().revision()));
                }
                Ok(Request::Close(reply)) => {
                    close = Some(reply);
                    break;
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => return,
            }
        }
        if close.is_some() {
            break;
        }
        let updates = scheduler.service();
        let mut deadline = None;
        if let Some(active) = &pending {
            let result = match active.wait.poll_updates(&scheduler, &updates) {
                Ok(Poll::Matched(value)) => Some(Ok(convert_observation(value))),
                Ok(Poll::Pending { deadline: due }) => {
                    deadline = Some(due);
                    None
                }
                Err(error) => Some(Err(wait_error(error))),
            };
            if let Some(result) = result {
                let _ = pending.take().unwrap().result.send(result);
            }
        }
        scheduler.wait(deadline.map(|due| due.saturating_duration_since(Instant::now())));
    }
    if let Some(pending) = pending {
        let _ = pending.result.send(Err(BindingError::Closed));
    }
    // Reply only after transport teardown has terminated/reaped the owned child.
    drop(scheduler);
    if let Some(reply) = close {
        let _ = reply.send(Ok(()));
    }
}
