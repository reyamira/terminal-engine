use super::*;
use std::{
    collections::{BinaryHeap, HashMap, VecDeque},
    sync::{Arc, Mutex},
};
use tokio::{
    sync::{Notify, watch},
    task::JoinHandle,
    time::Instant,
};
use tokio_util::sync::CancellationToken;

pub(super) struct Principal {
    grant: Option<Grant>,
    end: CancellationToken,
    sequence: u64,
}

pub(super) struct Entry {
    owner: EndpointId,
    command: Command,
    task: watch::Sender<Task>,
    cancel: CancellationToken,
    reason: Option<Status>,
    deadline: Instant,
    result: Option<TaskResult>,
    artifacts: Vec<(Artifact, Vec<u8>)>,
}

#[derive(Default)]
pub(super) struct State {
    principals: HashMap<EndpointId, Principal>,
    tasks: HashMap<Uuid, Entry>,
    queue: VecDeque<Uuid>,
    history: VecDeque<Uuid>,
    history_bytes: usize,
    #[cfg(all(unix, feature = "delivery-store"))]
    journal: Option<durable::Journal>,
    journal_error: Option<String>,
}

pub(super) struct Shared {
    pub(super) policy: Policy,
    state: Mutex<State>,
    wake: Notify,
    pub(super) stop: CancellationToken,
    pub(super) serving: std::sync::atomic::AtomicBool,
}

/// Cloneable handle. Tasks belong to this supervisor, not a network connection.
#[derive(Clone)]
pub struct Service {
    pub(super) shared: Arc<Shared>,
}

/// Explicit opt-in owner. Dropping it cancels all unfinished tasks.
/// Call `shutdown` to wait for process cleanup before dropping the runtime.
pub struct Server {
    service: Service,
    workers: Vec<JoinHandle<()>>,
}

impl Server {
    pub async fn start(mut policy: Policy) -> Result<Self> {
        policy.validate()?;
        Self::start_with_state(policy, State::default())
    }

    /// Opt in to restart recovery with a private, exclusively owned redb file.
    /// Grants are never restored. Opening and recovery run on a blocking worker.
    #[cfg(all(unix, feature = "delivery-store"))]
    pub async fn start_durable(
        mut policy: Policy,
        path: impl AsRef<std::path::Path>,
    ) -> Result<Self> {
        policy.validate()?;
        let path = path.as_ref().to_path_buf();
        let limits = policy.limits.clone();
        let state = tokio::task::spawn_blocking(move || {
            State::recover(durable::Journal::open(&path)?, &limits)
        })
        .await
        .map_err(|error| Error::Uncertain(format!("execution journal recovery: {error}")))??;
        Self::start_with_state(policy, state)
    }

    fn start_with_state(policy: Policy, state: State) -> Result<Self> {
        #[cfg(not(unix))]
        return Err(invalid("execution process supervision requires Unix"));
        #[cfg(unix)]
        {
            let shared = Arc::new(Shared {
                policy,
                state: Mutex::new(state),
                wake: Notify::new(),
                stop: CancellationToken::new(),
                serving: std::sync::atomic::AtomicBool::new(false),
            });
            let workers = (0..shared.policy.limits.workers)
                .map(|_| tokio::spawn(worker(shared.clone())))
                .collect();
            Ok(Self {
                service: Service { shared },
                workers,
            })
        }
    }

    pub fn service(&self) -> Service {
        self.service.clone()
    }

    pub async fn shutdown(mut self) {
        self.service.shared.stop.cancel();
        for worker in self.workers.drain(..) {
            let _ = worker.await;
        }
        // Workers finish running tasks; queued tasks must also become terminal.
        let shared = &self.service.shared;
        let mut state = shared.state.lock().unwrap();
        let queued: Vec<_> = state.queue.iter().copied().collect();
        for id in queued {
            state.cancel(id, Status::Cancelled, &shared.policy.limits);
        }
        // Service handles and detached deadline tasks can outlive the owner.
        // Release the exclusive journal lock before shutdown returns.
        #[cfg(all(unix, feature = "delivery-store"))]
        drop(state.journal.take());
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.service.shared.stop.cancel();
    }
}

impl Service {
    /// Effective owner-selected resource limits after server validation.
    pub fn limits(&self) -> &Limits {
        &self.shared.policy.limits
    }

    pub fn transport_config(&self) -> &TransportConfig {
        &self.shared.policy.transport
    }

    /// Local administration only. Remote requests cannot create grants.
    /// Lifetime identity admission uses `Limits::principals`, including revoked peers.
    pub fn set_grant(&self, peer: EndpointId, grant: Grant) -> Result<()> {
        if !grant.valid()
            || grant
                .operations
                .iter()
                .any(|name| !self.shared.policy.operations.contains_key(name))
        {
            return Err(invalid("invalid execution grant"));
        }
        let mut state = self.shared.state.lock().unwrap();
        if !state.principals.contains_key(&peer)
            && state.principals.len() >= self.shared.policy.limits.principals
        {
            return Err(Error::Busy);
        }
        state.revoke(peer, &self.shared.policy.limits);
        let principal = state.principals.entry(peer).or_insert_with(|| Principal {
            grant: None,
            end: CancellationToken::new(),
            sequence: 0,
        });
        principal.grant = Some(grant);
        principal.end = CancellationToken::new();
        Ok(())
    }

    pub fn revoke(&self, peer: EndpointId) {
        self.shared
            .state
            .lock()
            .unwrap()
            .revoke(peer, &self.shared.policy.limits);
    }

    pub(super) fn authorized(&self, peer: EndpointId) -> Result<()> {
        if self.shared.stop.is_cancelled() {
            return Err(Error::Denied);
        }
        self.shared
            .state
            .lock()
            .unwrap()
            .principal(peer)
            .map(|_| ())
    }

    pub(super) fn connection_grant(
        &self,
        peer: EndpointId,
    ) -> Result<(CancellationToken, Option<u64>)> {
        self.authorized(peer)?;
        let state = self.shared.state.lock().unwrap();
        let principal = state.principal(peer)?;
        Ok((
            principal.end.clone(),
            principal.grant.as_ref().unwrap().expires_unix_ms,
        ))
    }

    /// Last accepted sequence, including evicted results. Persist your next value
    /// across reconnections; a fresh client may query this value before submission.
    pub fn last_sequence(&self, peer: EndpointId) -> Result<u64> {
        self.authorized(peer)?;
        Ok(self.shared.state.lock().unwrap().principal(peer)?.sequence)
    }

    pub fn submit(&self, peer: EndpointId, command: Command) -> Result<Task> {
        self.authorized(peer)?;
        let mut state = self.shared.state.lock().unwrap();
        if self.shared.stop.is_cancelled() {
            return Err(Error::Denied);
        }
        if let Some(error) = &state.journal_error {
            return Err(Error::Uncertain(error.clone()));
        }
        let principal = state.principal(peer)?;
        let grant = principal.grant.as_ref().unwrap();
        if !grant.operations.contains(&command.operation) {
            return Err(Error::Denied);
        }
        if let Some(entry) = state.tasks.get(&command.id) {
            if entry.owner != peer || entry.command != command {
                return Err(Error::Denied);
            }
            return Ok(entry.task.borrow().clone());
        }
        if command.sequence <= principal.sequence {
            return Err(invalid("execution sequence was already used"));
        }
        let operation = &self.shared.policy.operations[&command.operation];
        operation.validate_parameters(&command)?;
        let timeout = command
            .timeout_ms
            .map(Duration::from_millis)
            .unwrap_or(operation.timeout);
        if timeout.is_zero() || timeout > operation.timeout {
            return Err(invalid("invalid execution deadline"));
        }
        if state.queue.len() >= self.shared.policy.limits.queue {
            return Err(Error::Busy);
        }
        let grant_end = principal.end.clone();
        let grant_expiry = grant.expires_unix_ms;
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or_else(|| invalid("execution deadline cannot be represented"))?;
        let task = Task {
            id: command.id,
            sequence: command.sequence,
            operation: command.operation.clone(),
            status: Status::Queued,
            submitted_unix_ms: now_ms(),
            started_unix_ms: None,
            finished_unix_ms: None,
        };
        #[cfg(all(unix, feature = "delivery-store"))]
        if let Some(journal) = &state.journal {
            if let Err(error) = journal.reserve(peer, &command, &task) {
                state.journal_error = Some(error.to_string());
                return Err(error);
            }
        }
        let (sender, mut receiver) = watch::channel(task.clone());
        let id = command.id;
        state.principals.get_mut(&peer).unwrap().sequence = command.sequence;
        state.tasks.insert(
            id,
            Entry {
                owner: peer,
                command,
                task: sender,
                cancel: CancellationToken::new(),
                reason: None,
                deadline,
                result: None,
                artifacts: Vec::new(),
            },
        );
        state.queue.push_back(id);
        drop(state);
        self.shared.wake.notify_one();
        let shared = self.shared.clone();
        // One timer per bounded queued/running task. Completion stops the timer.
        tokio::spawn(async move {
            let grant_deadline = grant_expiry.and_then(|expiry| {
                Instant::now().checked_add(Duration::from_millis(expiry.saturating_sub(now_ms())))
            });
            let expiry = async {
                match grant_deadline {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending().await,
                }
            };
            let reason = tokio::select! {
                biased;
                _ = shared.stop.cancelled() => Some(Status::Cancelled),
                _ = grant_end.cancelled() => Some(Status::Cancelled),
                _ = expiry => Some(Status::Cancelled),
                _ = tokio::time::sleep_until(deadline) => Some(Status::TimedOut),
                _ = async {
                    loop {
                        if receiver.borrow_and_update().status.finished() { break; }
                        if receiver.changed().await.is_err() { break; }
                    }
                } => None,
            };
            if let Some(reason) = reason {
                shared
                    .state
                    .lock()
                    .unwrap()
                    .cancel(id, reason, &shared.policy.limits);
            }
        });
        Ok(task)
    }

    pub fn status(&self, peer: EndpointId, id: Uuid) -> Result<Task> {
        self.authorized(peer)?;
        let state = self.shared.state.lock().unwrap();
        Ok(state.entry(peer, id)?.task.borrow().clone())
    }

    pub fn result(&self, peer: EndpointId, id: Uuid) -> Result<Option<TaskResult>> {
        self.authorized(peer)?;
        let state = self.shared.state.lock().unwrap();
        let entry = state.entry(peer, id)?;
        let mut result = entry.result.clone();
        if !state.principal(peer)?.grant.as_ref().unwrap().artifacts {
            if let Some(result) = &mut result {
                result.artifacts.clear();
            }
        }
        Ok(result)
    }

    pub fn cancel(&self, peer: EndpointId, id: Uuid) -> Result<Task> {
        self.authorized(peer)?;
        let mut state = self.shared.state.lock().unwrap();
        state.entry(peer, id)?;
        state.cancel(id, Status::Cancelled, &self.shared.policy.limits);
        Ok(state.entry(peer, id)?.task.borrow().clone())
    }

    /// Wait for completion or the caller's bounded long-poll deadline.
    pub async fn wait(&self, peer: EndpointId, id: Uuid, timeout: Duration) -> Result<Task> {
        if timeout > self.shared.policy.transport.wait_timeout {
            return Err(invalid("execution wait exceeds the host deadline"));
        }
        self.authorized(peer)?;
        let (mut changes, grant_end) = {
            let state = self.shared.state.lock().unwrap();
            (
                state.entry(peer, id)?.task.subscribe(),
                state.principal(peer)?.end.clone(),
            )
        };
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or_else(|| invalid("execution wait deadline cannot be represented"))?;
        loop {
            if changes.borrow_and_update().status.finished() {
                break;
            }
            tokio::select! {
                _ = self.shared.stop.cancelled() => return Err(Error::Denied),
                _ = grant_end.cancelled() => return Err(Error::Denied),
                _ = tokio::time::sleep_until(deadline) => break,
                changed = changes.changed() => if changed.is_err() { break; },
            }
        }
        self.status(peer, id)
    }

    /// A bounded metadata page, never other principals' tasks or output payloads.
    pub fn history(
        &self,
        peer: EndpointId,
        before_sequence: Option<u64>,
        limit: usize,
    ) -> Result<Vec<Task>> {
        if !(1..=self.shared.policy.limits.history_page).contains(&limit) {
            return Err(invalid("invalid history page size"));
        }
        self.authorized(peer)?;
        let state = self.shared.state.lock().unwrap();
        let grant = state.principal(peer)?.grant.as_ref().unwrap();
        let mut selected = BinaryHeap::new();
        for (id, entry) in &state.tasks {
            let task = entry.task.borrow();
            if entry.owner != peer
                || !grant.operations.contains(&task.operation)
                || before_sequence.is_some_and(|before| task.sequence >= before)
            {
                continue;
            }
            let candidate = std::cmp::Reverse((task.sequence, *id));
            if selected.len() < limit {
                selected.push(candidate);
            } else if selected.peek().is_some_and(|oldest| candidate < *oldest) {
                selected.pop();
                selected.push(candidate);
            }
        }
        let tasks = selected
            .into_sorted_vec()
            .into_iter()
            .map(|std::cmp::Reverse((_, id))| state.tasks[&id].task.borrow().clone())
            .collect();
        Ok(tasks)
    }

    pub fn environment(&self, peer: EndpointId) -> Result<Environment> {
        self.authorized(peer)?;
        let state = self.shared.state.lock().unwrap();
        let grant = state.principal(peer)?.grant.as_ref().unwrap();
        if !grant.environment {
            return Err(Error::Denied);
        }
        Ok(Environment {
            os: std::env::consts::OS.into(),
            architecture: std::env::consts::ARCH.into(),
            engine_version: env!("CARGO_PKG_VERSION").into(),
            limits: Some(self.shared.policy.limits.clone()),
            transport: Some(self.shared.policy.transport.clone()),
            operations: grant
                .operations
                .iter()
                .map(|name| {
                    let op = &self.shared.policy.operations[name];
                    OperationInfo {
                        name: name.clone(),
                        parameters: op.parameters.clone(),
                        timeout_ms: op.timeout.as_millis() as u64,
                    }
                })
                .collect(),
        })
    }

    pub fn artifact_manifest(
        &self,
        peer: EndpointId,
        id: Uuid,
        name: &str,
    ) -> Result<ArtifactManifest> {
        self.authorized(peer)?;
        let state = self.shared.state.lock().unwrap();
        if !state.principal(peer)?.grant.as_ref().unwrap().artifacts {
            return Err(Error::Denied);
        }
        let entry = state.entry(peer, id)?;
        let (artifact, bytes) = entry
            .artifacts
            .iter()
            .find(|(artifact, _)| artifact.name == name)
            .ok_or_else(|| invalid("artifact is unavailable"))?;
        Ok(ArtifactManifest {
            task: id,
            artifact: artifact.clone(),
            chunks: bytes
                .chunks(ARTIFACT_CHUNK)
                .map(crate::artifact::digest)
                .collect(),
        })
    }

    pub fn artifact(
        &self,
        peer: EndpointId,
        id: Uuid,
        name: &str,
        offset: u64,
    ) -> Result<ArtifactRange> {
        self.authorized(peer)?;
        let state = self.shared.state.lock().unwrap();
        if !state.principal(peer)?.grant.as_ref().unwrap().artifacts {
            return Err(Error::Denied);
        }
        let entry = state.entry(peer, id)?;
        let (artifact, bytes) = entry
            .artifacts
            .iter()
            .find(|(artifact, _)| artifact.name == name)
            .ok_or_else(|| invalid("artifact is unavailable"))?;
        let offset = usize::try_from(offset).map_err(|_| invalid("invalid artifact offset"))?;
        if offset > bytes.len() {
            return Err(invalid("invalid artifact offset"));
        }
        Ok(ArtifactRange {
            artifact: artifact.clone(),
            offset: offset as u64,
            bytes: bytes[offset..(offset + ARTIFACT_CHUNK).min(bytes.len())].to_vec(),
        })
    }
}

impl State {
    #[cfg(all(unix, feature = "delivery-store"))]
    fn recover(journal: durable::Journal, limits: &Limits) -> Result<Self> {
        let recovery = journal.recover(limits)?;
        let mut state = Self::default();
        for (peer, sequence) in recovery.peers {
            state.principals.insert(
                peer,
                Principal {
                    grant: None,
                    end: CancellationToken::new(),
                    sequence,
                },
            );
        }
        for (record, artifacts) in recovery.tasks {
            let id = record.task.id;
            let result = record.result.unwrap();
            state.history_bytes += result.stdout.bytes.len()
                + result.stderr.bytes.len()
                + artifacts
                    .iter()
                    .map(|(_, bytes)| bytes.len())
                    .sum::<usize>();
            state.history.push_back(id);
            state.tasks.insert(
                id,
                Entry {
                    owner: record.owner,
                    command: record.command,
                    task: watch::channel(record.task).0,
                    cancel: CancellationToken::new(),
                    reason: None,
                    deadline: Instant::now(),
                    result: Some(result),
                    artifacts,
                },
            );
        }
        state.journal = Some(journal);
        Ok(state)
    }

    fn principal(&self, peer: EndpointId) -> Result<&Principal> {
        self.principals
            .get(&peer)
            .filter(|p| p.grant.as_ref().is_some_and(Grant::valid) && !p.end.is_cancelled())
            .ok_or(Error::Denied)
    }

    fn entry(&self, peer: EndpointId, id: Uuid) -> Result<&Entry> {
        let grant = self.principal(peer)?.grant.as_ref().unwrap();
        self.tasks
            .get(&id)
            .filter(|entry| {
                entry.owner == peer && grant.operations.contains(&entry.command.operation)
            })
            .ok_or(Error::Denied)
    }

    fn revoke(&mut self, peer: EndpointId, limits: &Limits) {
        if let Some(principal) = self.principals.get_mut(&peer) {
            principal.end.cancel();
            principal.grant = None;
        }
        let unfinished: Vec<_> = self
            .tasks
            .iter()
            .filter_map(|(id, entry)| {
                (entry.owner == peer && !entry.task.borrow().status.finished()).then_some(*id)
            })
            .collect();
        for id in unfinished {
            self.cancel(id, Status::Cancelled, limits);
        }
    }

    fn cancel(&mut self, id: Uuid, reason: Status, limits: &Limits) {
        let Some(entry) = self.tasks.get_mut(&id) else {
            return;
        };
        if entry.task.borrow().status.finished() {
            return;
        }
        let reason = *entry.reason.get_or_insert(reason);
        entry.cancel.cancel();
        if entry.task.borrow().status == Status::Queued {
            self.queue.retain(|queued| *queued != id);
            self.finish(id, empty_result(reason), Vec::new(), limits);
        }
    }

    fn finish(
        &mut self,
        id: Uuid,
        mut result: TaskResult,
        artifacts: Vec<(Artifact, Vec<u8>)>,
        limits: &Limits,
    ) {
        let entry = self.tasks.get_mut(&id).unwrap();
        if entry.task.borrow().status.finished() {
            return;
        }
        if let Some(reason) = entry.reason {
            result.status = reason;
        }
        let mut task = entry.task.borrow().clone();
        task.status = result.status;
        task.finished_unix_ms = Some(now_ms());
        self.history_bytes += result.stdout.bytes.len()
            + result.stderr.bytes.len()
            + artifacts.iter().map(|(_, data)| data.len()).sum::<usize>();
        entry.result = Some(result);
        entry.artifacts = artifacts;
        self.history.push_back(id);
        let mut evicted_ids = Vec::new();
        while self.history.len() > limits.history || self.history_bytes > limits.history_bytes {
            let oldest = self.history.pop_front().unwrap();
            let evicted = self.tasks.remove(&oldest).unwrap();
            evicted_ids.push(oldest);
            let result = evicted.result.unwrap();
            self.history_bytes -= result.stdout.bytes.len()
                + result.stderr.bytes.len()
                + evicted
                    .artifacts
                    .iter()
                    .map(|(_, data)| data.len())
                    .sum::<usize>();
        }
        #[cfg(all(unix, feature = "delivery-store"))]
        if let Some(journal) = &self.journal {
            let entry = &self.tasks[&id];
            if let Err(error) = journal.finish(
                entry.owner,
                &entry.command,
                &task,
                entry.result.as_ref().unwrap(),
                &entry.artifacts,
                &evicted_ids,
            ) {
                self.journal_error = Some(error.to_string());
                self.tasks
                    .get_mut(&id)
                    .unwrap()
                    .result
                    .as_mut()
                    .unwrap()
                    .errors
                    .push(format!("{error}; completion is not durable"));
            }
        }
        self.tasks[&id].task.send_replace(task);
    }
}

pub(super) fn empty_result(status: Status) -> TaskResult {
    TaskResult {
        status,
        exit_code: None,
        stdout: Capture::default(),
        stderr: Capture::default(),
        artifacts: Vec::new(),
        errors: Vec::new(),
    }
}

async fn worker(shared: Arc<Shared>) {
    loop {
        let (id, command, cancel, deadline) = {
            let wake = shared.wake.notified();
            tokio::pin!(wake);
            // Register before inspecting the queue; notify_one stores only one permit.
            wake.as_mut().enable();
            if shared.stop.is_cancelled() {
                return;
            }
            let work = {
                let mut state = shared.state.lock().unwrap();
                let mut work = None;
                while let Some(id) = state.queue.pop_front() {
                    let entry = &state.tasks[&id];
                    let reason =
                        if state.journal_error.is_some() || state.entry(entry.owner, id).is_err() {
                            Some(Status::Cancelled)
                        } else if Instant::now() >= entry.deadline {
                            Some(Status::TimedOut)
                        } else {
                            entry.reason
                        };
                    if let Some(reason) = reason {
                        state.cancel(id, reason, &shared.policy.limits);
                        continue;
                    }
                    let entry = state.tasks.get_mut(&id).unwrap();
                    entry.task.send_modify(|task| {
                        task.status = Status::Running;
                        task.started_unix_ms = Some(now_ms());
                    });
                    work = Some((
                        id,
                        entry.command.clone(),
                        entry.cancel.clone(),
                        entry.deadline,
                    ));
                    break;
                }
                work
            };
            let Some(work) = work else {
                tokio::select! { _ = shared.stop.cancelled() => return, _ = &mut wake => continue }
            };
            // Drop the registered waiter before running; only idle workers may
            // consume notifications for subsequently queued tasks.
            work
        };
        let operation = &shared.policy.operations[&command.operation];
        let (result, artifacts) = process::run(
            operation,
            &command,
            &shared.policy.limits,
            &cancel,
            &shared.stop,
            deadline,
        )
        .await;
        shared
            .state
            .lock()
            .unwrap()
            .finish(id, result, artifacts, &shared.policy.limits);
    }
}

#[cfg(all(test, unix))]
#[path = "tests.rs"]
mod tests;
