use super::*;
use tokio::{task::JoinSet, time::Instant};
use tokio_util::sync::CancellationToken;

/// Commands for one authenticated host, in strictly increasing sequence order.
/// Other producers must coordinate their sequences separately.
#[non_exhaustive]
pub struct HostPlan {
    pub client: Client,
    pub commands: Vec<Command>,
}

impl HostPlan {
    pub fn new(client: Client, commands: Vec<Command>) -> Self {
        Self { client, commands }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum StopReason {
    Cancelled,
    Deadline,
}

#[derive(Debug)]
#[non_exhaustive]
pub enum CommandOutcome {
    /// No submission was attempted.
    NotSubmitted,
    #[non_exhaustive]
    Completed { task: Task, result: TaskResult },
    /// The task can still be running. An uncertain submission has no task reply.
    #[non_exhaustive]
    Failed { task: Option<Task>, error: Error },
    /// Cancellation is best effort within the original deadline. Without a task
    /// reply, submission is uncertain, even if the cancellation request failed.
    #[non_exhaustive]
    Stopped {
        task: Option<Task>,
        reason: StopReason,
        cancellation: Result<Task>,
    },
}

#[derive(Debug)]
#[non_exhaustive]
pub struct CommandReport {
    pub command: Command,
    pub outcome: CommandOutcome,
}

#[derive(Debug)]
#[non_exhaustive]
pub struct HostReport {
    pub peer: EndpointId,
    pub commands: Vec<CommandReport>,
}

/// Bounded coordination over existing connections; no discovery or reconnection.
/// A host error stops its plan. Other hosts continue. No submission is retried.
pub struct Coordinator {
    parallel_hosts: usize,
}

impl Coordinator {
    pub fn new(parallel_hosts: usize) -> Result<Self> {
        if !(1..=32).contains(&parallel_hosts) {
            return Err(invalid("execution concurrency must be between 1 and 32"));
        }
        Ok(Self { parallel_hosts })
    }

    /// One deadline covers the whole group, including cancellation requests.
    /// Dropping this future cannot cancel remote work: retain the command UUIDs.
    pub async fn run(
        &self,
        plans: Vec<HostPlan>,
        deadline: Instant,
        cancel: CancellationToken,
    ) -> Result<Vec<HostReport>> {
        validate(&plans)?;
        let mut reports: Vec<_> = (0..plans.len()).map(|_| None).collect();
        let mut pending = plans.into_iter().enumerate();
        let mut active = JoinSet::new();
        loop {
            while active.len() < self.parallel_hosts {
                let Some((index, plan)) = pending.next() else {
                    break;
                };
                let cancel = cancel.clone();
                active.spawn(async move { (index, run_host(plan, deadline, &cancel).await) });
            }
            let Some(joined) = active.join_next().await else {
                break;
            };
            let (index, report) = joined.map_err(|error| Error::Remote(error.to_string()))?;
            reports[index] = Some(report);
        }
        Ok(reports.into_iter().map(Option::unwrap).collect())
    }
}

fn validate(plans: &[HostPlan]) -> Result<()> {
    if plans.len() > 64 || plans.iter().map(|plan| plan.commands.len()).sum::<usize>() > 256 {
        return Err(invalid("execution group exceeds host or command limits"));
    }
    let mut peers = BTreeSet::new();
    for plan in plans {
        if !peers.insert(plan.client.peer()) {
            return Err(invalid("execution group repeats a peer"));
        }
        let mut sequence = 0;
        let mut ids = BTreeSet::new();
        for command in &plan.commands {
            if command.sequence <= sequence || !ids.insert(command.id) {
                return Err(invalid(
                    "execution plan repeats an ID or has unordered sequences",
                ));
            }
            sequence = command.sequence;
        }
    }
    Ok(())
}

fn stop_reason(deadline: Instant, cancel: &CancellationToken) -> Option<StopReason> {
    if cancel.is_cancelled() {
        Some(StopReason::Cancelled)
    } else if Instant::now() >= deadline {
        Some(StopReason::Deadline)
    } else {
        None
    }
}

async fn bounded<T>(
    deadline: Instant,
    cancel: &CancellationToken,
    operation: impl Future<Output = Result<T>>,
) -> std::result::Result<Result<T>, StopReason> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(StopReason::Cancelled),
        _ = tokio::time::sleep_until(deadline) => Err(StopReason::Deadline),
        result = operation => Ok(result),
    }
}

async fn stopped(
    client: &Client,
    id: Uuid,
    task: Option<Task>,
    reason: StopReason,
    deadline: Instant,
) -> CommandOutcome {
    let cancellation = if Instant::now() >= deadline {
        Err(Error::Disconnected(
            "execution group deadline; cancellation not acknowledged".into(),
        ))
    } else {
        tokio::time::timeout_at(deadline, client.cancel(id))
            .await
            .unwrap_or_else(|_| {
                Err(Error::Disconnected(
                    "execution cancellation deadline".into(),
                ))
            })
    };
    CommandOutcome::Stopped {
        task,
        reason,
        cancellation,
    }
}

async fn run_command(
    client: &Client,
    command: &Command,
    deadline: Instant,
    cancel: &CancellationToken,
) -> CommandOutcome {
    let mut task = match bounded(deadline, cancel, client.submit(command.clone())).await {
        Ok(Ok(task)) => task,
        Ok(Err(error)) => return CommandOutcome::Failed { task: None, error },
        Err(reason) => return stopped(client, command.id, None, reason, deadline).await,
    };
    while !task.status.finished() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match bounded(
            deadline,
            cancel,
            client.wait(command.id, remaining.min(policy::MAX_WAIT)),
        )
        .await
        {
            Ok(Ok(update)) => task = update,
            Ok(Err(error)) => {
                return CommandOutcome::Failed {
                    task: Some(task),
                    error,
                };
            }
            Err(reason) => return stopped(client, command.id, Some(task), reason, deadline).await,
        }
    }
    match bounded(deadline, cancel, client.result(command.id)).await {
        Ok(Ok(Some(result))) => CommandOutcome::Completed { task, result },
        Ok(result) => CommandOutcome::Failed {
            task: Some(task),
            error: result
                .err()
                .unwrap_or_else(|| invalid("finished task result is unavailable")),
        },
        Err(reason) => stopped(client, command.id, Some(task), reason, deadline).await,
    }
}

async fn run_host(plan: HostPlan, deadline: Instant, cancel: &CancellationToken) -> HostReport {
    let mut report = HostReport {
        peer: plan.client.peer(),
        commands: Vec::with_capacity(plan.commands.len()),
    };
    let mut halted = false;
    for command in plan.commands {
        let outcome = if halted || stop_reason(deadline, cancel).is_some() {
            CommandOutcome::NotSubmitted
        } else {
            run_command(&plan.client, &command, deadline, cancel).await
        };
        halted = !matches!(&outcome, CommandOutcome::Completed { result, .. } if result.status == Status::Succeeded);
        report.commands.push(CommandReport { command, outcome });
    }
    report
}

#[cfg(all(test, unix))]
mod tests;
