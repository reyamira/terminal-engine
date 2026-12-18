use super::*;

mod budgets;
mod limits;
use crate::{HostTransport, PtySize, Session, SessionOptions};
use std::{
    io::{self, Write},
    sync::{Arc, Mutex},
};

struct Host(Arc<Mutex<Vec<u8>>>);
impl Write for Host {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
impl HostTransport for Host {
    fn resize(&mut self, _: PtySize) -> io::Result<()> {
        Ok(())
    }
}
fn attached(scheduler: &mut Scheduler) -> (SessionId, Arc<Mutex<Vec<u8>>>) {
    let log = Arc::new(Mutex::new(Vec::new()));
    let session = Session::attach(SessionOptions::default(), Host(log.clone())).unwrap();
    (scheduler.insert(session).unwrap(), log)
}
fn step(id: &str, session: SessionId, action: WorkflowAction) -> WorkflowStep {
    WorkflowStep {
        id: id.into(),
        session,
        dependencies: vec![],
        when: None,
        action,
    }
}
fn feed(scheduler: &mut Scheduler, id: SessionId, bytes: &[u8]) {
    scheduler
        .with_session(id, |session| session.feed(bytes))
        .unwrap()
        .1
        .unwrap();
}
fn complete(workflow: &mut Workflow, scheduler: &mut Scheduler) -> WorkflowOutput {
    for _ in 0..32 {
        if let WorkflowPoll::Completed(output) = workflow.poll(scheduler).unwrap() {
            return output;
        }
    }
    panic!("workflow did not complete in bounded owner turns");
}

#[test]
fn branches_and_concurrent_sessions_trigger_guarded_input_once() {
    let mut scheduler = Scheduler::default();
    let (first, first_log) = attached(&mut scheduler);
    let (second, second_log) = attached(&mut scheduler);
    let mut yes = step(
        "yes",
        first,
        WorkflowAction::InputFrom {
            bytes: b"approved".to_vec(),
            step: "ready".into(),
        },
    );
    yes.when = Some(BranchDependency {
        step: "branch".into(),
        matched: true,
    });
    let mut no = step(
        "no",
        first,
        WorkflowAction::Input {
            bytes: b"wrong".to_vec(),
            guard: RevisionGuard::default(),
        },
    );
    no.when = Some(BranchDependency {
        step: "branch".into(),
        matched: false,
    });
    let mut branch = step(
        "branch",
        first,
        WorkflowAction::Branch {
            condition: Condition::VisibleText("ready".into()),
        },
    );
    branch.dependencies.push("ready".into());
    let spec = WorkflowSpec {
        steps: vec![
            yes,
            no,
            branch,
            step(
                "ready",
                first,
                WorkflowAction::Wait {
                    condition: Condition::VisibleText("ready".into()),
                },
            ),
            step(
                "parallel",
                second,
                WorkflowAction::Input {
                    bytes: b"parallel".to_vec(),
                    guard: RevisionGuard::default(),
                },
            ),
        ],
        ..WorkflowSpec::default()
    };
    let mut workflow = Workflow::new(&scheduler, spec).unwrap();
    assert!(matches!(
        workflow.poll(&mut scheduler).unwrap(),
        WorkflowPoll::Pending { .. }
    ));
    assert_eq!(*second_log.lock().unwrap(), b"parallel");
    assert!(first_log.lock().unwrap().is_empty());
    feed(&mut scheduler, first, b"ready");
    let output = complete(&mut workflow, &mut scheduler);
    assert_eq!(output.status, WorkflowStatus::Succeeded);
    assert_eq!(*first_log.lock().unwrap(), b"approved");
    assert_eq!(output.steps[1].status, WorkflowStepStatus::Skipped);
    assert_eq!(
        workflow.poll(&mut scheduler).unwrap_err().code,
        WorkflowErrorCode::AlreadyCompleted
    );
}

#[test]
fn subscription_deliveries_trigger_only_after_requested_matches() {
    let mut scheduler = Scheduler::default();
    let (id, log) = attached(&mut scheduler);
    let spec = WorkflowSpec {
        steps: vec![
            step(
                "changes",
                id,
                WorkflowAction::Subscribe {
                    condition: Condition::EventAfter {
                        cursor: 0,
                        kind: Some("output".into()),
                    },
                    matches: 2,
                },
            ),
            step(
                "send",
                id,
                WorkflowAction::InputFrom {
                    bytes: b"triggered".to_vec(),
                    step: "changes".into(),
                },
            ),
        ],
        ..WorkflowSpec::default()
    };
    let mut workflow = Workflow::new(&scheduler, spec).unwrap();
    feed(&mut scheduler, id, b"one");
    assert!(matches!(
        workflow.poll(&mut scheduler).unwrap(),
        WorkflowPoll::Pending { .. }
    ));
    assert!(log.lock().unwrap().is_empty());
    assert!(matches!(
        workflow.poll(&mut scheduler).unwrap(),
        WorkflowPoll::Pending { .. }
    ));
    assert!(log.lock().unwrap().is_empty());
    feed(&mut scheduler, id, b"two");
    let output = complete(&mut workflow, &mut scheduler);
    assert_eq!(output.status, WorkflowStatus::Succeeded);
    assert!(matches!(
        output.steps[0].result,
        Some(WorkflowValue::Subscription { matches: 2, .. })
    ));
    assert_eq!(*log.lock().unwrap(), b"triggered");
}

#[test]
fn stale_observation_blocks_input_and_skips_dependents_without_stopping_other_sessions() {
    let mut scheduler = Scheduler::default();
    let (id, log) = attached(&mut scheduler);
    let (other, other_log) = attached(&mut scheduler);
    let mut dependent = step(
        "dependent",
        id,
        WorkflowAction::Input {
            bytes: b"never".to_vec(),
            guard: RevisionGuard::default(),
        },
    );
    dependent.dependencies.push("send".into());
    let spec = WorkflowSpec {
        steps: vec![
            step("snapshot", id, WorkflowAction::Capture),
            step(
                "send",
                id,
                WorkflowAction::InputFrom {
                    bytes: b"stale".to_vec(),
                    step: "snapshot".into(),
                },
            ),
            dependent,
            step(
                "other",
                other,
                WorkflowAction::Input {
                    bytes: b"other".to_vec(),
                    guard: RevisionGuard::default(),
                },
            ),
        ],
        max_steps_per_poll: 1,
        ..WorkflowSpec::default()
    };
    let mut workflow = Workflow::new(&scheduler, spec).unwrap();
    workflow.poll(&mut scheduler).unwrap();
    feed(&mut scheduler, id, b"changed");
    let output = complete(&mut workflow, &mut scheduler);
    assert_eq!(output.status, WorkflowStatus::Failed);
    assert_eq!(
        output.steps[1].diagnostic.as_ref().unwrap().code,
        WorkflowErrorCode::StaleRevision
    );
    assert_eq!(output.steps[2].status, WorkflowStepStatus::Skipped);
    assert!(log.lock().unwrap().is_empty());
    assert_eq!(*other_log.lock().unwrap(), b"other");
}

#[test]
fn cancellation_and_deadline_retain_partial_subscription_results() {
    let mut scheduler = Scheduler::default();
    let (id, log) = attached(&mut scheduler);
    let mut workflow = Workflow::new(
        &scheduler,
        WorkflowSpec {
            steps: vec![
                step(
                    "changes",
                    id,
                    WorkflowAction::Subscribe {
                        condition: Condition::RevisionChanged(0),
                        matches: 2,
                    },
                ),
                step(
                    "send",
                    id,
                    WorkflowAction::InputFrom {
                        bytes: b"never".to_vec(),
                        step: "changes".into(),
                    },
                ),
            ],
            ..WorkflowSpec::default()
        },
    )
    .unwrap();
    feed(&mut scheduler, id, b"one");
    workflow.poll(&mut scheduler).unwrap();
    workflow.cancellation_handle().cancel();
    let output = complete(&mut workflow, &mut scheduler);
    assert_eq!(output.status, WorkflowStatus::Cancelled);
    assert!(matches!(
        output.steps[0].result,
        Some(WorkflowValue::Subscription { matches: 1, .. })
    ));
    assert!(log.lock().unwrap().is_empty());
    let mut expired = Workflow::new(
        &scheduler,
        WorkflowSpec {
            steps: vec![step(
                "send",
                id,
                WorkflowAction::Input {
                    bytes: b"never".to_vec(),
                    guard: RevisionGuard::default(),
                },
            )],
            timeout: Duration::ZERO,
            ..WorkflowSpec::default()
        },
    )
    .unwrap();
    assert_eq!(
        complete(&mut expired, &mut scheduler).status,
        WorkflowStatus::TimedOut
    );
    assert!(log.lock().unwrap().is_empty());
}

#[test]
fn invalid_graph_and_byte_bounds_fail_before_any_input() {
    let mut scheduler = Scheduler::default();
    let (id, log) = attached(&mut scheduler);
    let mut first = step(
        "first",
        id,
        WorkflowAction::Input {
            bytes: b"never".to_vec(),
            guard: RevisionGuard::default(),
        },
    );
    first.dependencies.push("second".into());
    let mut second = step("second", id, WorkflowAction::Capture);
    second.dependencies.push("first".into());
    let spec = WorkflowSpec {
        steps: vec![first, second],
        ..WorkflowSpec::default()
    };
    assert_eq!(
        spec.validate().unwrap_err().code,
        WorkflowErrorCode::InvalidSpec
    );
    assert!(Workflow::new(&scheduler, spec).is_err());
    let spec = WorkflowSpec {
        steps: vec![step(
            "large",
            id,
            WorkflowAction::Input {
                bytes: b"large".to_vec(),
                guard: RevisionGuard::default(),
            },
        )],
        max_input_bytes_per_poll: 4,
        ..WorkflowSpec::default()
    };
    assert_eq!(
        spec.validate().unwrap_err().code,
        WorkflowErrorCode::InvalidSpec
    );
    assert!(log.lock().unwrap().is_empty());
}

#[test]
fn input_byte_budget_yields_and_serialized_results_keep_order() {
    let mut scheduler = Scheduler::default();
    let (id, log) = attached(&mut scheduler);
    let spec = WorkflowSpec {
        steps: vec![
            step(
                "first",
                id,
                WorkflowAction::Input {
                    bytes: b"aa".to_vec(),
                    guard: RevisionGuard::default(),
                },
            ),
            step(
                "second",
                id,
                WorkflowAction::Input {
                    bytes: b"bb".to_vec(),
                    guard: RevisionGuard::default(),
                },
            ),
        ],
        max_input_bytes_per_poll: 2,
        ..WorkflowSpec::default()
    };
    let spec: WorkflowSpec = serde_json::from_value(serde_json::to_value(&spec).unwrap()).unwrap();
    let mut workflow = Workflow::new(&scheduler, spec).unwrap();
    let WorkflowPoll::Pending { deadline } = workflow.poll(&mut scheduler).unwrap() else {
        panic!("byte budget did not yield");
    };
    assert!(deadline <= Instant::now());
    assert_eq!(*log.lock().unwrap(), b"aa");
    let output = complete(&mut workflow, &mut scheduler);
    assert_eq!(*log.lock().unwrap(), b"aabb");
    let value = serde_json::to_value(output).unwrap();
    assert_eq!(value["steps"][0]["id"], "first");
    assert_eq!(value["steps"][1]["status"], "succeeded");
}

#[cfg(all(feature = "pty", unix))]
#[test]
fn real_two_pty_workflow_runs_exit_waits_and_dependent_input() {
    use std::process::Command;
    let mut scheduler = Scheduler::default();
    let mut first = Command::new("sh");
    first.args([
        "-c",
        "printf ready; IFS= read -r line; printf 'received:%s' \"$line\"",
    ]);
    let first = scheduler
        .insert(Session::spawn_command(SessionOptions::default(), first).unwrap())
        .unwrap();
    let mut second = Command::new("printf");
    second.arg("parallel");
    let second = scheduler
        .insert(Session::spawn_command(SessionOptions::default(), second).unwrap())
        .unwrap();
    let mut input = step(
        "input",
        first,
        WorkflowAction::InputFrom {
            bytes: b"answer\n".to_vec(),
            step: "ready".into(),
        },
    );
    input.dependencies.push("parallel_exit".into());
    let mut exit = step(
        "first_exit",
        first,
        WorkflowAction::Wait {
            condition: Condition::Exited,
        },
    );
    exit.dependencies.push("input".into());
    let mut workflow = Workflow::new(
        &scheduler,
        WorkflowSpec {
            steps: vec![
                step(
                    "ready",
                    first,
                    WorkflowAction::Wait {
                        condition: Condition::VisibleText("ready".into()),
                    },
                ),
                step(
                    "parallel_exit",
                    second,
                    WorkflowAction::Wait {
                        condition: Condition::Exited,
                    },
                ),
                input,
                exit,
            ],
            timeout: Duration::from_secs(3),
            ..WorkflowSpec::default()
        },
    )
    .unwrap();
    let output = workflow.run(&mut scheduler, |_, _| Ok(())).unwrap();
    assert_eq!(output.status, WorkflowStatus::Succeeded, "{output:?}");
    let Some(WorkflowValue::Observation { observation }) = &output.steps[3].result else {
        panic!("missing exit observation");
    };
    assert!(observation.visible_text.contains("received:answer"));
    assert!(observation.output_drained);
}

#[test]
fn journal_gaps_and_owner_service_errors_return_structured_step_diagnostics() {
    let mut scheduler = Scheduler::default();
    let id = scheduler
        .insert(
            Session::replay(SessionOptions {
                event_retention: Some(0),
                ..SessionOptions::default()
            })
            .unwrap(),
        )
        .unwrap();
    feed(&mut scheduler, id, b"lost event");
    let mut workflow = Workflow::new(
        &scheduler,
        WorkflowSpec {
            steps: vec![step(
                "event",
                id,
                WorkflowAction::Subscribe {
                    condition: Condition::EventAfter {
                        cursor: 0,
                        kind: Some("output".into()),
                    },
                    matches: 1,
                },
            )],
            ..WorkflowSpec::default()
        },
    )
    .unwrap();
    let output = complete(&mut workflow, &mut scheduler);
    assert_eq!(output.status, WorkflowStatus::Failed);
    assert!(matches!(
        output.steps[0].diagnostic.as_ref().unwrap().details,
        Some(WorkflowErrorDetails::EventGap { cursor: 0, .. })
    ));
    let (id, log) = attached(&mut scheduler);
    let mut workflow = Workflow::new(
        &scheduler,
        WorkflowSpec {
            steps: vec![step(
                "send",
                id,
                WorkflowAction::Input {
                    bytes: b"never".to_vec(),
                    guard: RevisionGuard::default(),
                },
            )],
            ..WorkflowSpec::default()
        },
    )
    .unwrap();
    let updates = [SessionUpdate {
        id,
        revision: 0,
        changed: false,
        bytes_consumed: 0,
        alive: true,
        output_drained: true,
        error: Some("parser failed".into()),
    }];
    let WorkflowPoll::Completed(output) = workflow.poll_updates(&mut scheduler, &updates).unwrap()
    else {
        panic!("service failure did not finish");
    };
    assert_eq!(
        output.steps[0].diagnostic.as_ref().unwrap().code,
        WorkflowErrorCode::Session
    );
    assert!(log.lock().unwrap().is_empty());
}

#[test]
fn blocking_owner_wakes_on_shared_cancellation_without_condition_timers() {
    let mut scheduler = Scheduler::default();
    let (id, log) = attached(&mut scheduler);
    let mut workflow = Workflow::new(
        &scheduler,
        WorkflowSpec {
            steps: vec![step(
                "never",
                id,
                WorkflowAction::Wait {
                    condition: Condition::VisibleText("never".into()),
                },
            )],
            ..WorkflowSpec::default()
        },
    )
    .unwrap();
    let cancel = workflow.cancellation_handle();
    let (started, receive) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        receive.recv().unwrap();
        cancel.cancel();
    });
    let mut started = Some(started);
    let output = workflow
        .run(&mut scheduler, |_, _| {
            if let Some(started) = started.take() {
                started.send(()).unwrap();
            }
            Ok(())
        })
        .unwrap();
    worker.join().unwrap();
    assert_eq!(output.status, WorkflowStatus::Cancelled);
    assert!(log.lock().unwrap().is_empty());
}

#[test]
fn many_idle_conditions_sleep_after_budget_yields_and_resume_on_output() {
    let mut scheduler = Scheduler::default();
    let (id, _) = attached(&mut scheduler);
    let mut steps = Vec::new();
    for index in 0..4 {
        steps.push(step(
            &format!("wait_{index}"),
            id,
            WorkflowAction::Wait {
                condition: Condition::VisibleText("ready".into()),
            },
        ));
        steps.push(step(
            &format!("event_{index}"),
            id,
            WorkflowAction::Subscribe {
                condition: Condition::EventAfter {
                    cursor: 0,
                    kind: Some("output".into()),
                },
                matches: 1,
            },
        ));
    }
    let mut workflow = Workflow::new(
        &scheduler,
        WorkflowSpec {
            steps,
            max_steps_per_poll: 1,
            ..WorkflowSpec::default()
        },
    )
    .unwrap();
    let mut slept = false;
    for _ in 0..16 {
        let WorkflowPoll::Pending { deadline } = workflow.poll(&mut scheduler).unwrap() else {
            panic!("conditions matched without output");
        };
        if deadline == workflow.deadline() {
            slept = true;
            break;
        }
    }
    assert!(
        slept,
        "cached conditions caused unbounded immediate wakeups"
    );
    feed(&mut scheduler, id, b"ready");
    let output = complete(&mut workflow, &mut scheduler);
    assert_eq!(output.status, WorkflowStatus::Succeeded);
    assert!(
        output
            .steps
            .iter()
            .all(|step| step.status == WorkflowStepStatus::Succeeded)
    );
}
