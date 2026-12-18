use super::*;
use crate::automation::{
    ConditionPoll, Error, Observation, Poll, Subscription, Wait, conditional_action,
    driver::check_updates, subscription::EvaluationKey,
};
use std::{
    collections::HashMap,
    sync::{Arc, atomic::AtomicBool},
};

pub(super) struct Step {
    result: WorkflowStepResult,
    dependencies: Vec<usize>,
    branch: Option<(usize, bool)>,
    input_source: Option<usize>,
    action: Option<WorkflowAction>,
    active: Option<Active>,
    started: Option<Instant>,
}

pub(super) struct OutputBudget {
    limit: usize,
    retained: usize,
}

enum Active {
    Wait {
        wait: Wait,
        key: Option<EvaluationKey>,
        next: Instant,
    },
    Subscription {
        subscription: Subscription,
        target: usize,
        matches: usize,
        next: Instant,
    },
    Branch(Wait),
    Input {
        bytes: Vec<u8>,
        guard: RevisionGuard,
    },
    Capture,
}

impl Workflow {
    /// Validate the whole graph and all sessions before any input can execute.
    /// Start one absolute deadline now, including time before the first poll.
    pub fn new(scheduler: &Scheduler, spec: WorkflowSpec) -> Result<Self, WorkflowError> {
        Self::new_with_limits(scheduler, spec, WorkflowLimits::default())
    }

    /// Use trusted host resource ceilings; the specification cannot raise them.
    pub fn new_with_limits(
        scheduler: &Scheduler,
        spec: WorkflowSpec,
        limits: WorkflowLimits,
    ) -> Result<Self, WorkflowError> {
        spec.validate_with_limits(&limits)?;
        for step in &spec.steps {
            if scheduler.session(step.session).is_none() {
                return Err(from_error(
                    Error::MissingSession(step.session),
                    Some(&step.id),
                ));
            }
        }
        let started = Instant::now();
        let deadline = started
            .checked_add(spec.timeout)
            .ok_or_else(|| from_error(Error::DeadlineOverflow, None))?;
        let ids: HashMap<_, _> = spec
            .steps
            .iter()
            .enumerate()
            .map(|(index, step)| (step.id.as_str(), index))
            .collect();
        let links: Vec<_> = spec
            .steps
            .iter()
            .map(|step| {
                (
                    step.dependencies
                        .iter()
                        .map(|id| ids[id.as_str()])
                        .collect::<Vec<_>>(),
                    step.when
                        .as_ref()
                        .map(|branch| (ids[branch.step.as_str()], branch.matched)),
                    match &step.action {
                        WorkflowAction::InputFrom { step, .. } => Some(ids[step.as_str()]),
                        _ => None,
                    },
                )
            })
            .collect();
        let steps = spec
            .steps
            .into_iter()
            .zip(links)
            .map(|(step, (dependencies, branch, input_source))| Step {
                result: WorkflowStepResult {
                    id: step.id,
                    session: step.session,
                    status: WorkflowStepStatus::Pending,
                    elapsed: Duration::ZERO,
                    result: None,
                    diagnostic: None,
                },
                dependencies,
                branch,
                input_source,
                action: Some(step.action),
                active: None,
                started: None,
            })
            .collect();
        Ok(Self {
            effective_config: WorkflowEffectiveConfig {
                limits,
                timeout: spec.timeout,
                max_concurrency: spec.max_concurrency,
                max_steps_per_poll: spec.max_steps_per_poll,
                max_input_bytes_per_poll: spec.max_input_bytes_per_poll,
                max_output_bytes: spec.max_output_bytes,
            },
            steps,
            started,
            deadline,
            cancel: Cancel {
                cancelled: Arc::new(AtomicBool::new(false)),
                wake: scheduler.wake_handle(),
            },
            output_budget: OutputBudget {
                limit: spec.max_output_bytes,
                retained: 0,
            },
            cursor: 0,
            completed: false,
        })
    }

    /// Inspect serviced state without consuming updates or borrowing the owner afterward.
    /// A step failure skips its dependents; independent work continues.
    pub fn poll_updates(
        &mut self,
        scheduler: &mut Scheduler,
        updates: &[SessionUpdate],
    ) -> Result<WorkflowPoll, WorkflowError> {
        if self.completed {
            return Err(completed_error());
        }
        if let Some(output) = self.check_control() {
            return Ok(WorkflowPoll::Completed(output));
        }
        // Apply errors before any input, including input still waiting on dependencies.
        for step in &mut self.steps {
            if !terminal(step.result.status)
                && let Err(error) = check_updates(step.result.session, updates)
            {
                step.fail(error);
            }
        }
        let mut running = self
            .steps
            .iter()
            .filter(|step| step.result.status == WorkflowStepStatus::Running)
            .count();
        let mut attempts = 0;
        let mut bytes = 0;
        let mut visited = 0;
        let mut yielded = false;
        while visited < self.steps.len() {
            if let Some(output) = self.check_control() {
                return Ok(WorkflowPoll::Completed(output));
            }
            if attempts == self.effective_config.max_steps_per_poll {
                yielded = true;
                break;
            }
            let index = self.cursor;
            self.cursor = (self.cursor + 1) % self.steps.len();
            visited += 1;
            if terminal(self.steps[index].result.status) {
                continue;
            }
            if self.steps[index].result.status == WorkflowStepStatus::Pending {
                match self.readiness(index) {
                    Readiness::Blocked => continue,
                    Readiness::Skip { dependency, branch } => {
                        self.steps[index].result.diagnostic = Some(WorkflowError {
                            code: if branch {
                                WorkflowErrorCode::BranchNotSelected
                            } else {
                                WorkflowErrorCode::DependencyFailed
                            },
                            message: if branch {
                                "branch selected the other path"
                            } else {
                                "dependency did not succeed"
                            }
                            .into(),
                            step: Some(self.steps[index].result.id.clone()),
                            details: Some(WorkflowErrorDetails::Dependency {
                                step: self.steps[dependency].result.id.clone(),
                            }),
                        });
                        self.steps[index].finish(WorkflowStepStatus::Skipped);
                        attempts += 1;
                        continue;
                    }
                    Readiness::Ready if running == self.effective_config.max_concurrency => {
                        continue;
                    }
                    Readiness::Ready => {
                        let input_guard =
                            self.steps[index].input_source.map(|source| {
                                match &self.steps[source].result.result {
                                    Some(WorkflowValue::Observation { observation })
                                    | Some(WorkflowValue::Subscription { observation, .. }) => {
                                        observation.revisions
                                    }
                                    _ => unreachable!(
                                        "validated input observation completed without evidence"
                                    ),
                                }
                            });
                        self.steps[index].start(self.deadline, &self.cancel, input_guard);
                        running += 1;
                    }
                }
            }
            let step = &mut self.steps[index];
            match step.poll_due(scheduler) {
                Ok(false) => continue,
                Ok(true) => {}
                Err(error) => {
                    step.fail(error);
                    running -= 1;
                    attempts += 1;
                    continue;
                }
            }
            if let Some(Active::Input { bytes: input, .. }) = &step.active {
                if input.len() > self.effective_config.max_input_bytes_per_poll - bytes {
                    yielded = true;
                    continue;
                }
                // Charge the whole attempt before transport calls: writes and flushes
                // can fail after delivering bytes, without a successful result.
                bytes += input.len();
            }
            attempts += 1;
            if let Err(error) = step.advance(
                scheduler,
                self.deadline,
                &self.cancel,
                &mut self.output_budget,
            ) {
                step.fail(error);
            }
            if terminal(step.result.status) {
                running -= 1;
            }
        }
        if let Some(output) = self.check_control() {
            return Ok(WorkflowPoll::Completed(output));
        }
        if self.steps.iter().all(|step| terminal(step.result.status)) {
            let status = if self
                .steps
                .iter()
                .any(|step| step.result.status == WorkflowStepStatus::Failed)
            {
                WorkflowStatus::Failed
            } else {
                WorkflowStatus::Succeeded
            };
            return Ok(WorkflowPoll::Completed(self.output(status)));
        }
        let mut deadline = self.deadline;
        for (index, step) in self.steps.iter().enumerate() {
            if step.result.status == WorkflowStepStatus::Pending {
                if matches!(self.readiness(index), Readiness::Skip { .. })
                    || (running < self.effective_config.max_concurrency
                        && matches!(self.readiness(index), Readiness::Ready))
                {
                    yielded = true;
                }
            }
            if let Some(active) = &step.active {
                deadline = deadline.min(active.deadline(self.deadline));
            }
        }
        if yielded {
            deadline = Instant::now();
        }
        Ok(WorkflowPoll::Pending { deadline })
    }

    fn readiness(&self, index: usize) -> Readiness {
        let step = &self.steps[index];
        let mut blocked = false;
        for dependency in step
            .dependencies
            .iter()
            .copied()
            .chain(step.branch.map(|branch| branch.0))
            .chain(step.input_source)
        {
            let status = self.steps[dependency].result.status;
            if terminal(status) {
                if status != WorkflowStepStatus::Succeeded {
                    return Readiness::Skip {
                        dependency,
                        branch: false,
                    };
                }
            } else {
                blocked = true;
            }
        }
        if blocked {
            return Readiness::Blocked;
        }
        if let Some((branch, expected)) = step.branch {
            let Some(WorkflowValue::Branch { matched }) = &self.steps[branch].result.result else {
                unreachable!("validated branch dependency completed without a branch result");
            };
            if *matched != expected {
                return Readiness::Skip {
                    dependency: branch,
                    branch: true,
                };
            }
        }
        Readiness::Ready
    }

    fn check_control(&mut self) -> Option<WorkflowOutput> {
        if self.cancel.is_cancelled() {
            Some(self.finish_all(
                WorkflowStatus::Cancelled,
                from_error(Error::Cancelled, None),
            ))
        } else if Instant::now() >= self.deadline {
            Some(self.finish_all(WorkflowStatus::TimedOut, from_error(Error::TimedOut, None)))
        } else {
            None
        }
    }

    pub(super) fn finish_all(
        &mut self,
        status: WorkflowStatus,
        diagnostic: WorkflowError,
    ) -> WorkflowOutput {
        let step_status = match status {
            WorkflowStatus::Cancelled => WorkflowStepStatus::Cancelled,
            WorkflowStatus::TimedOut => WorkflowStepStatus::TimedOut,
            _ => WorkflowStepStatus::Failed,
        };
        for step in &mut self.steps {
            if terminal(step.result.status) {
                continue;
            }
            let mut diagnostic = diagnostic.clone();
            diagnostic.step = Some(step.result.id.clone());
            step.result.diagnostic = Some(diagnostic);
            step.finish(step_status);
        }
        self.output(status)
    }

    fn output(&mut self, status: WorkflowStatus) -> WorkflowOutput {
        self.completed = true;
        WorkflowOutput {
            status,
            steps: std::mem::take(&mut self.steps)
                .into_iter()
                .map(|step| step.result)
                .collect(),
            elapsed: self.started.elapsed(),
        }
    }
}

enum Readiness {
    Ready,
    Blocked,
    Skip { dependency: usize, branch: bool },
}

impl Step {
    fn start(&mut self, deadline: Instant, cancel: &Cancel, input_guard: Option<RevisionGuard>) {
        let started = Instant::now();
        self.started = Some(started);
        self.result.status = WorkflowStepStatus::Running;
        let wait = |condition| Wait {
            id: self.result.session,
            condition,
            started,
            deadline,
            cancel: cancel.clone(),
            input: None,
        };
        self.active = Some(match self.action.take().expect("pending step action") {
            WorkflowAction::Wait { condition } => Active::Wait {
                wait: wait(condition),
                key: None,
                next: deadline,
            },
            WorkflowAction::Subscribe { condition, matches } => Active::Subscription {
                subscription: Subscription::from_wait(wait(condition)),
                target: matches,
                matches: 0,
                next: deadline,
            },
            WorkflowAction::Branch { condition } => Active::Branch(wait(condition)),
            WorkflowAction::Input { bytes, guard } => Active::Input { bytes, guard },
            WorkflowAction::InputFrom { bytes, .. } => Active::Input {
                bytes,
                guard: input_guard.expect("validated input observation"),
            },
            WorkflowAction::Capture => Active::Capture,
        });
    }
    fn poll_due(&self, scheduler: &Scheduler) -> Result<bool, Error> {
        let session = scheduler
            .session(self.result.session)
            .ok_or(Error::MissingSession(self.result.session))?;
        let now = Instant::now();
        match self.active.as_ref().expect("running step action") {
            Active::Wait { key, next, .. } => {
                Ok(*key != Some(EvaluationKey::capture(session)) || now >= *next)
            }
            Active::Subscription { subscription, .. } => subscription.poll_due(scheduler, now),
            Active::Input { .. } => session.automation_input_ready().map_err(Error::Session),
            Active::Branch(_) | Active::Capture => Ok(true),
        }
    }

    /// Failed writes are never retried, even with partial delivery.
    fn advance(
        &mut self,
        scheduler: &mut Scheduler,
        deadline: Instant,
        cancel: &Cancel,
        output_budget: &mut OutputBudget,
    ) -> Result<(), Error> {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if Instant::now() >= deadline {
            return Err(Error::TimedOut);
        }
        let session = scheduler
            .session(self.result.session)
            .ok_or(Error::MissingSession(self.result.session))?;
        let value = match self.active.as_mut().expect("running step action") {
            Active::Wait { wait, key, next } => {
                let current = EvaluationKey::capture(session);
                let polled = wait.poll(scheduler)?;
                *key = Some(current);
                match polled {
                    Poll::Pending { deadline } => {
                        *next = deadline;
                        return Ok(());
                    }
                    Poll::Matched(observation) => WorkflowValue::Observation {
                        observation: observation.into(),
                    },
                }
            }
            Active::Subscription {
                subscription,
                target,
                matches,
                next,
            } => match subscription.poll(scheduler)? {
                Poll::Pending { deadline } => {
                    *next = deadline;
                    return Ok(());
                }
                Poll::Matched(observation) => {
                    *matches += 1;
                    *next = deadline;
                    let value = WorkflowValue::Subscription {
                        matches: *matches,
                        observation: observation.into(),
                    };
                    if *matches < *target {
                        self.retain(value, output_budget);
                        return Ok(());
                    }
                    value
                }
            },
            Active::Branch(wait) => WorkflowValue::Branch {
                matched: matches!(
                    wait.evaluate_at(scheduler, Instant::now())?,
                    ConditionPoll::Matched { .. }
                ),
            },
            Active::Input { bytes, guard } => {
                let receipt =
                    match conditional_action(scheduler, self.result.session, *guard, |session| {
                        session.send_tracked(bytes)
                    }) {
                        Err(Error::PendingOutput) => return Ok(()),
                        result => result?,
                    };
                WorkflowValue::Input {
                    bytes: bytes.len(),
                    receipt,
                }
            }
            Active::Capture => WorkflowValue::Observation {
                observation: Observation::capture(session)?.into(),
            },
        };
        if self.retain(value, output_budget) {
            self.finish(WorkflowStepStatus::Succeeded);
        }
        Ok(())
    }

    fn retain(&mut self, value: WorkflowValue, budget: &mut OutputBudget) -> bool {
        let observation_bytes = visible_bytes(&value);
        let previous_bytes = self.result.result.as_ref().map_or(0, visible_bytes);
        let retained_without_previous = budget.retained - previous_bytes;
        if observation_bytes > budget.limit - retained_without_previous {
            self.result.diagnostic = Some(WorkflowError {
                code: WorkflowErrorCode::OutputLimit,
                message: "observation exceeds the aggregate retained output limit".into(),
                step: Some(self.result.id.clone()),
                details: Some(WorkflowErrorDetails::OutputLimit {
                    limit_bytes: budget.limit,
                    retained_bytes: budget.retained,
                    observation_bytes,
                }),
            });
            self.finish(WorkflowStepStatus::Failed);
            return false;
        }
        budget.retained = retained_without_previous + observation_bytes;
        self.result.result = Some(value);
        true
    }

    fn finish(&mut self, status: WorkflowStepStatus) {
        self.result.status = status;
        self.result.elapsed = self
            .started
            .map_or(Duration::ZERO, |started| started.elapsed());
        self.active = None;
        self.action = None;
    }

    fn fail(&mut self, error: Error) {
        let status = match &error {
            Error::Cancelled => WorkflowStepStatus::Cancelled,
            Error::TimedOut => WorkflowStepStatus::TimedOut,
            _ => WorkflowStepStatus::Failed,
        };
        self.result.diagnostic = Some(from_error(error, Some(&self.result.id)));
        self.finish(status);
    }
}

impl Active {
    fn deadline(&self, total: Instant) -> Instant {
        match self {
            Self::Wait { next, .. } | Self::Subscription { next, .. } => *next,
            _ => total,
        }
    }
}

fn terminal(status: WorkflowStepStatus) -> bool {
    !matches!(
        status,
        WorkflowStepStatus::Pending | WorkflowStepStatus::Running
    )
}

fn visible_bytes(value: &WorkflowValue) -> usize {
    match value {
        WorkflowValue::Observation { observation }
        | WorkflowValue::Subscription { observation, .. } => observation.visible_text.len(),
        WorkflowValue::Branch { .. } | WorkflowValue::Input { .. } => 0,
    }
}

impl From<Observation> for WorkflowObservation {
    fn from(value: Observation) -> Self {
        Self {
            revisions: value.revisions,
            visible_text: value.visible_text,
            output_drained: value.output_drained,
        }
    }
}

pub(super) fn completed_error() -> WorkflowError {
    from_error(Error::AlreadyCompleted, None)
}

fn from_error(error: Error, step: Option<&str>) -> WorkflowError {
    let code = match &error {
        Error::MissingSession(_) => WorkflowErrorCode::MissingSession,
        Error::Cancelled => WorkflowErrorCode::Cancelled,
        Error::TimedOut => WorkflowErrorCode::TimedOut,
        Error::AlreadyCompleted => WorkflowErrorCode::AlreadyCompleted,
        Error::DeadlineOverflow => WorkflowErrorCode::DeadlineOverflow,
        Error::StaleRevision { .. } => WorkflowErrorCode::StaleRevision,
        Error::SignalGap { .. } => WorkflowErrorCode::SignalGap,
        Error::EventGap { .. } => WorkflowErrorCode::EventGap,
        Error::Driver(_) => WorkflowErrorCode::Driver,
        Error::Session(_) | Error::PendingOutput | Error::InputExceedsBudget { .. } => {
            WorkflowErrorCode::Session
        }
    };
    let details = match &error {
        Error::MissingSession(session) => {
            Some(WorkflowErrorDetails::MissingSession { session: *session })
        }
        Error::StaleRevision { expected, actual } => Some(WorkflowErrorDetails::StaleRevision {
            expected: *expected,
            actual: *actual,
        }),
        Error::SignalGap {
            after_revision,
            oldest_revision,
        } => Some(WorkflowErrorDetails::SignalGap {
            after_revision: *after_revision,
            oldest_revision: *oldest_revision,
        }),
        Error::EventGap {
            cursor,
            oldest_sequence,
        } => Some(WorkflowErrorDetails::EventGap {
            cursor: *cursor,
            oldest_sequence: *oldest_sequence,
        }),
        _ => None,
    };
    WorkflowError {
        code,
        message: error.to_string(),
        step: step.map(str::to_owned),
        details,
    }
}
