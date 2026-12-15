use crate::contract::{self, Failure, Snapshot, TerminalContract, TerminalRequest, TerminalSync};
use std::{
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use terminal_engine::{Scheduler, SchedulerWake, SessionId, SessionOptions, automation};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

pub(crate) struct Connection {
    sender: mpsc::Sender<Message>,
    wake: SchedulerWake,
    worker: Option<thread::JoinHandle<()>>,
}

struct Call {
    request: TerminalRequest,
    cancellation: CancellationToken,
    reply: oneshot::Sender<Result<serde_json::Value, Failure>>,
}

enum Message {
    Call(Call),
    Shutdown,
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
    pub(crate) fn new() -> Result<Self, Failure> {
        let (sender, receiver) = mpsc::channel();
        let (ready, started) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("terminal-operations".into())
            .spawn(move || {
                let mut engine = Engine {
                    scheduler: Scheduler::default(),
                    latest: None,
                };
                if ready.send(engine.scheduler.wake_handle()).is_ok() {
                    engine.run(receiver);
                }
            })
            .map_err(|error| Failure::new("engine_start", error))?;
        let wake = started
            .recv()
            .map_err(|error| Failure::new("engine_start", error))?;
        Ok(Self {
            sender,
            wake,
            worker: Some(worker),
        })
    }

    pub(crate) async fn call(
        &self,
        request: TerminalRequest,
        cancellation: CancellationToken,
    ) -> Result<serde_json::Value, Failure> {
        let token = cancellation.child_token();
        let mut guard = CancelOnDrop {
            token: token.clone(),
            wake: self.wake.clone(),
            armed: true,
        };
        let (reply, response) = oneshot::channel();
        self.sender
            .send(Message::Call(Call {
                request,
                cancellation: token.clone(),
                reply,
            }))
            .map_err(|_| Failure::new("engine_stopped", "The session owner has stopped."))?;
        self.wake.wake();
        tokio::select! {
            biased;
            _ = token.cancelled() => Err(Failure::new("cancelled", "The operation was cancelled.")),
            result = response => {
                guard.armed = false;
                result.map_err(|_| Failure::new("engine_stopped", "The session owner has stopped."))?
            }
        }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        let _ = self.sender.send(Message::Shutdown);
        self.wake.wake();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct Pending {
    wait: automation::Wait,
    cancellation: CancellationToken,
    reply: oneshot::Sender<Result<serde_json::Value, Failure>>,
}

struct Engine {
    scheduler: Scheduler,
    latest: Option<SessionId>,
}

fn engine_error(error: impl ToString) -> Failure {
    Failure::new("engine", error)
}
fn wait_error(error: automation::Error) -> Failure {
    let code = match &error {
        automation::Error::Cancelled => "cancelled",
        automation::Error::TimedOut => "timed_out",
        automation::Error::MissingSession(_) => "missing_session",
        _ => "engine",
    };
    Failure::new(code, error)
}

fn snapshot(observation: automation::Observation) -> Result<Snapshot, Failure> {
    Ok(Snapshot {
        session: serde_json::to_value(observation.session)
            .map_err(engine_error)?
            .into(),
        visible_text: observation.visible_text,
        intelligence: serde_json::to_value(observation.intelligence)
            .map_err(engine_error)?
            .into(),
        output_drained: observation.output_drained,
    })
}

impl Engine {
    fn id(&self, value: &str) -> Result<SessionId, Failure> {
        let id = if value == "latest" {
            self.latest
                .ok_or_else(|| Failure::new("missing_session", "No latest session exists."))?
        } else {
            serde_json::from_value(serde_json::Value::String(value.into())).map_err(|_| {
                Failure::new("invalid_session", "Expected a session UUID or latest.")
            })?
        };
        self.scheduler
            .session(id)
            .map(|_| id)
            .ok_or_else(|| Failure::new("missing_session", "The session does not exist."))
    }

    fn capture(&self, id: SessionId) -> Result<Snapshot, Failure> {
        snapshot(
            automation::Observation::capture(
                self.scheduler.session(id).ok_or_else(|| {
                    Failure::new("missing_session", "The session does not exist.")
                })?,
            )
            .map_err(wait_error)?,
        )
    }

    fn begin_wait(&self, request: contract::Wait) -> Result<automation::Wait, Failure> {
        let id = self.id(&request.session_id)?;
        let condition = match request.condition {
            contract::Condition::VisibleText { text } => automation::Condition::VisibleText(text),
            contract::Condition::Idle { milliseconds } => {
                automation::Condition::Idle(Duration::from_millis(milliseconds))
            }
            contract::Condition::Exited => automation::Condition::Exited,
            contract::Condition::RevisionChanged { after } => {
                automation::Condition::RevisionChanged(after)
            }
            contract::Condition::Prompt => automation::Condition::Prompt,
        };
        automation::Wait::new(
            &self.scheduler,
            id,
            condition,
            Duration::from_millis(request.timeout_ms),
        )
        .map_err(wait_error)
    }

    fn run(&mut self, receiver: mpsc::Receiver<Message>) {
        let mut pending: Vec<Pending> = Vec::new();
        loop {
            let updates = self.scheduler.service();
            loop {
                match receiver.try_recv() {
                    Ok(Message::Shutdown) | Err(mpsc::TryRecvError::Disconnected) => return,
                    Err(mpsc::TryRecvError::Empty) => break,
                    Ok(Message::Call(call)) => {
                        if call.cancellation.is_cancelled() || call.reply.is_closed() {
                            let _ = call.reply.send(Err(Failure::new(
                                "cancelled",
                                "The operation was cancelled.",
                            )));
                            continue;
                        }
                        match call.request {
                            TerminalRequest::Wait { request } => match self.begin_wait(request) {
                                Ok(wait) => pending.push(Pending {
                                    wait,
                                    cancellation: call.cancellation,
                                    reply: call.reply,
                                }),
                                Err(error) => {
                                    let _ = call.reply.send(Err(error));
                                }
                            },
                            request => {
                                let result = TerminalContract::into_result(
                                    TerminalContract::dispatch_sync(self, request),
                                )
                                .map(Into::into);
                                let _ = call.reply.send(result);
                            }
                        }
                    }
                }
            }
            let mut deadline: Option<Instant> = None;
            let mut index = 0;
            while index < pending.len() {
                let item = &pending[index];
                if item.cancellation.is_cancelled() || item.reply.is_closed() {
                    item.wait.cancellation_handle().cancel();
                }
                let result = match item.wait.poll_updates(&self.scheduler, &updates) {
                    Ok(automation::Poll::Pending { deadline: due }) => {
                        deadline = Some(deadline.map_or(due, |current| current.min(due)));
                        index += 1;
                        continue;
                    }
                    Ok(automation::Poll::Matched(observation)) => snapshot(observation)
                        .and_then(|value| serde_json::to_value(value).map_err(engine_error)),
                    Err(error) => Err(wait_error(error)),
                };
                let item = pending.swap_remove(index);
                let _ = item.reply.send(result);
            }
            self.scheduler
                .wait(deadline.map(|due| due.saturating_duration_since(Instant::now())));
        }
    }
}

impl TerminalSync for Engine {
    fn spawn(&mut self, request: contract::Spawn) -> Result<Snapshot, Failure> {
        let mut command = std::process::Command::new(request.program);
        command.args(request.args);
        let options = SessionOptions {
            cwd: request.cwd.map(Into::into),
            columns: request.columns,
            rows: request.rows,
            shell_integration: false,
            ..SessionOptions::default()
        };
        let id = self
            .scheduler
            .spawn_command(options, command)
            .map_err(engine_error)?;
        self.latest = Some(id);
        self.capture(id)
    }

    fn observe(&mut self, request: contract::Observe) -> Result<Snapshot, Failure> {
        self.capture(self.id(&request.session_id)?)
    }

    fn send(&mut self, request: contract::Send) -> Result<Snapshot, Failure> {
        let id = self.id(&request.session_id)?;
        self.scheduler
            .with_session(id, |session| session.send(request.text.as_bytes()))
            .expect("validated session")
            .1
            .map_err(engine_error)?;
        self.capture(id)
    }

    fn wait(&mut self, request: contract::Wait) -> Result<Snapshot, Failure> {
        // The actor polls waits concurrently. This path also keeps generated local dispatch valid.
        let wait = self.begin_wait(request)?;
        snapshot(
            wait.run(&mut self.scheduler, |_, _| Ok(()))
                .map_err(wait_error)?,
        )
    }

    fn resize(&mut self, request: contract::Resize) -> Result<Snapshot, Failure> {
        let id = self.id(&request.session_id)?;
        self.scheduler
            .with_session(id, |session| {
                let info = session.info();
                session.resize(
                    request.columns,
                    request.rows,
                    info.cell_width,
                    info.cell_height,
                )
            })
            .expect("validated session")
            .1
            .map_err(engine_error)?;
        self.capture(id)
    }

    fn terminate(&mut self, request: contract::Terminate) -> Result<contract::Terminated, Failure> {
        let id = self.id(&request.session_id)?;
        drop(self.scheduler.remove(id));
        if self.latest == Some(id) {
            self.latest = None;
        }
        Ok(contract::Terminated {
            session_id: id.to_string(),
        })
    }
}
