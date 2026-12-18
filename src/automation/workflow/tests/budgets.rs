use super::*;

#[derive(Clone, Copy)]
enum Failure {
    PartialWrite,
    Flush,
}

struct FailingHost {
    failure: Failure,
    delivered: Arc<Mutex<Vec<u8>>>,
}

impl Write for FailingHost {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let mut delivered = self.delivered.lock().unwrap();
        match self.failure {
            Failure::PartialWrite if !delivered.is_empty() => {
                Err(io::Error::other("write failed after a delivered prefix"))
            }
            Failure::PartialWrite => {
                delivered.push(bytes[0]);
                Ok(1)
            }
            Failure::Flush => {
                delivered.extend_from_slice(bytes);
                Ok(bytes.len())
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self.failure {
            Failure::PartialWrite => Ok(()),
            Failure::Flush => Err(io::Error::other("flush failed after delivery")),
        }
    }
}

impl HostTransport for FailingHost {
    fn resize(&mut self, _: PtySize) -> io::Result<()> {
        Ok(())
    }
}

fn retained_bytes(output: &WorkflowOutput) -> usize {
    output
        .steps
        .iter()
        .filter_map(|step| step.result.as_ref())
        .map(|value| match value {
            WorkflowValue::Observation { observation }
            | WorkflowValue::Subscription { observation, .. } => observation.visible_text.len(),
            _ => 0,
        })
        .sum()
}

#[test]
fn failed_partial_writes_and_flushes_charge_the_full_poll_attempt() {
    for failure in [Failure::PartialWrite, Failure::Flush] {
        let mut scheduler = Scheduler::default();
        let delivered = Arc::new(Mutex::new(Vec::new()));
        let session = Session::attach(
            SessionOptions::default(),
            FailingHost {
                failure,
                delivered: delivered.clone(),
            },
        )
        .unwrap();
        let failed = scheduler.insert(session).unwrap();
        let (independent, independent_log) = attached(&mut scheduler);
        let mut workflow = Workflow::new(
            &scheduler,
            WorkflowSpec {
                steps: vec![
                    step(
                        "fails",
                        failed,
                        WorkflowAction::Input {
                            bytes: b"abc".to_vec(),
                            guard: RevisionGuard::capture(scheduler.session(failed).unwrap()),
                        },
                    ),
                    step(
                        "independent",
                        independent,
                        WorkflowAction::Input {
                            bytes: b"xyz".to_vec(),
                            guard: RevisionGuard::capture(scheduler.session(independent).unwrap()),
                        },
                    ),
                ],
                max_input_bytes_per_poll: 3,
                ..WorkflowSpec::default()
            },
        )
        .unwrap();
        assert!(matches!(
            workflow.poll(&mut scheduler).unwrap(),
            WorkflowPoll::Pending { .. }
        ));
        let expected: &[u8] = match failure {
            Failure::PartialWrite => b"a",
            Failure::Flush => b"abc",
        };
        assert_eq!(&*delivered.lock().unwrap(), expected);
        assert!(independent_log.lock().unwrap().is_empty());
        let output = complete(&mut workflow, &mut scheduler);
        assert_eq!(output.status, WorkflowStatus::Failed);
        assert_eq!(output.steps[0].status, WorkflowStepStatus::Failed);
        assert_eq!(
            output.steps[0].diagnostic.as_ref().unwrap().code,
            WorkflowErrorCode::Session
        );
        assert_eq!(output.steps[1].status, WorkflowStepStatus::Succeeded);
        assert_eq!(&*independent_log.lock().unwrap(), b"xyz");
        assert_eq!(&*delivered.lock().unwrap(), expected);
    }
}

#[test]
fn output_limit_defaults_preserve_old_requests_and_zero_allows_empty_text() {
    let mut scheduler = Scheduler::default();
    let (id, _) = attached(&mut scheduler);
    let mut spec = WorkflowSpec {
        steps: vec![step("capture", id, WorkflowAction::Capture)],
        ..WorkflowSpec::default()
    };
    let mut old_request = serde_json::to_value(&spec).unwrap();
    old_request
        .as_object_mut()
        .unwrap()
        .remove("max_output_bytes");
    assert_eq!(
        serde_json::from_value::<WorkflowSpec>(old_request)
            .unwrap()
            .max_output_bytes,
        DEFAULT_MAX_OUTPUT_BYTES
    );
    spec.max_output_bytes = MAX_OUTPUT_BYTES + 1;
    assert_eq!(
        spec.validate().unwrap_err().code,
        WorkflowErrorCode::InvalidSpec
    );
    spec.max_output_bytes = 0;
    let mut empty = Workflow::new(&scheduler, spec.clone()).unwrap();
    let output = complete(&mut empty, &mut scheduler);
    assert_eq!(output.status, WorkflowStatus::Succeeded);
    assert_eq!(retained_bytes(&output), 0);
    feed(&mut scheduler, id, b"x");
    let mut nonempty = Workflow::new(&scheduler, spec).unwrap();
    let output = complete(&mut nonempty, &mut scheduler);
    assert_eq!(output.status, WorkflowStatus::Failed);
    assert!(output.steps[0].result.is_none());
    let diagnostic = output.steps[0].diagnostic.as_ref().unwrap();
    assert_eq!(diagnostic.code, WorkflowErrorCode::OutputLimit);
    assert_eq!(
        diagnostic.details,
        Some(WorkflowErrorDetails::OutputLimit {
            limit_bytes: 0,
            retained_bytes: 0,
            observation_bytes: 1,
        })
    );
    let serialized = serde_json::to_value(&output).unwrap();
    assert_eq!(serialized["steps"][0]["diagnostic"]["code"], "output_limit");
}

#[test]
fn active_subscriptions_share_the_output_bound_and_preserve_accepted_evidence() {
    let mut scheduler = Scheduler::default();
    let (first, _) = attached(&mut scheduler);
    let (second, _) = attached(&mut scheduler);
    feed(&mut scheduler, first, b"abc");
    feed(&mut scheduler, second, b"def");
    let mut workflow = Workflow::new(
        &scheduler,
        WorkflowSpec {
            steps: vec![
                step(
                    "first",
                    first,
                    WorkflowAction::Subscribe {
                        condition: Condition::RevisionChanged(0),
                        matches: 4,
                    },
                ),
                step(
                    "second",
                    second,
                    WorkflowAction::Subscribe {
                        condition: Condition::RevisionChanged(0),
                        matches: 4,
                    },
                ),
                step("capture", first, WorkflowAction::Capture),
            ],
            max_concurrency: 3,
            max_output_bytes: 6,
            ..WorkflowSpec::default()
        },
    )
    .unwrap();
    assert!(matches!(
        workflow.poll(&mut scheduler).unwrap(),
        WorkflowPoll::Pending { .. }
    ));
    // Same-sized replacement must release the previous charge.
    feed(&mut scheduler, first, b"\rxyz");
    workflow.poll(&mut scheduler).unwrap();
    // Reject a larger replacement without dropping the accepted observation.
    feed(&mut scheduler, first, b"longer");
    workflow.poll(&mut scheduler).unwrap();
    workflow.cancellation_handle().cancel();
    let output = complete(&mut workflow, &mut scheduler);
    assert_eq!(output.status, WorkflowStatus::Cancelled);
    assert_eq!(output.steps[0].status, WorkflowStepStatus::Failed);
    assert_eq!(output.steps[1].status, WorkflowStepStatus::Cancelled);
    assert_eq!(output.steps[2].status, WorkflowStepStatus::Failed);
    assert_eq!(retained_bytes(&output), 6);
    let Some(WorkflowValue::Subscription {
        matches,
        observation,
    }) = &output.steps[0].result
    else {
        panic!("accepted subscription evidence was lost");
    };
    assert_eq!(*matches, 2);
    assert_eq!(observation.visible_text, "xyz");
    assert!(matches!(
        &output.steps[1].result,
        Some(WorkflowValue::Subscription { matches: 1, .. })
    ));
    assert_eq!(
        output.steps[0].diagnostic.as_ref().unwrap().details,
        Some(WorkflowErrorDetails::OutputLimit {
            limit_bytes: 6,
            retained_bytes: 6,
            observation_bytes: 9,
        })
    );
    assert_eq!(
        output.steps[2].diagnostic.as_ref().unwrap().details,
        Some(WorkflowErrorDetails::OutputLimit {
            limit_bytes: 6,
            retained_bytes: 6,
            observation_bytes: 3,
        })
    );
}

#[test]
fn large_observation_stress_keeps_aggregate_retention_within_both_limits() {
    let mut scheduler = Scheduler::default();
    let session = Session::attach(
        SessionOptions {
            columns: 256,
            rows: 128,
            ..SessionOptions::default()
        },
        Host(Arc::new(Mutex::new(Vec::new()))),
    )
    .unwrap();
    let id = scheduler.insert(session).unwrap();
    feed(&mut scheduler, id, &vec![b'x'; 256 * 128]);
    let text_bytes = scheduler
        .session(id)
        .unwrap()
        .read(crate::ReadScope::Viewport, crate::ReadFormat::Plain)
        .unwrap()
        .len();
    assert!(text_bytes >= 32 * 1024);
    for limit in [DEFAULT_MAX_OUTPUT_BYTES, MAX_OUTPUT_BYTES] {
        let mut workflow = Workflow::new(
            &scheduler,
            WorkflowSpec {
                steps: (0..MAX_STEPS)
                    .map(|index| step(&format!("capture_{index}"), id, WorkflowAction::Capture))
                    .collect(),
                max_steps_per_poll: MAX_STEPS,
                max_concurrency: MAX_STEPS,
                max_output_bytes: limit,
                ..WorkflowSpec::default()
            },
        )
        .unwrap();
        let output = complete(&mut workflow, &mut scheduler);
        assert_eq!(output.status, WorkflowStatus::Failed);
        assert_eq!(retained_bytes(&output), limit / text_bytes * text_bytes);
        let succeeded = output
            .steps
            .iter()
            .take_while(|step| step.status == WorkflowStepStatus::Succeeded)
            .count();
        assert_eq!(succeeded, limit / text_bytes);
        assert!(output.steps[succeeded..].iter().all(|step| {
            step.result.is_none()
                && step.diagnostic.as_ref().unwrap().code == WorkflowErrorCode::OutputLimit
        }));
    }
}
