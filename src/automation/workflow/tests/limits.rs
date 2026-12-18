use super::*;

#[test]
fn trusted_limits_raise_every_former_ceiling_without_request_overrides() {
    let mut scheduler = Scheduler::default();
    let (session, log) = attached(&mut scheduler);
    let mut spec = WorkflowSpec::default();
    spec.steps = (0..=MAX_STEPS)
        .map(|index| {
            step(
                &format!("capture_{index}"),
                session,
                WorkflowAction::Capture,
            )
        })
        .collect();
    spec.steps[0].id = "x".repeat(129);
    let mut dependent = step("dependent", session, WorkflowAction::Capture);
    dependent.dependencies = spec.steps.iter().map(|step| step.id.clone()).collect();
    spec.steps.push(dependent);
    let mut nested = Condition::Exited;
    for _ in 0..32 {
        nested = Condition::Not(Box::new(nested));
    }
    let mut children = vec![
        Condition::VisibleText("x".repeat(4 * MAX_INPUT_BYTES + 1)),
        nested,
    ];
    children.extend((0..MAX_STEPS).map(|_| Condition::Exited));
    spec.steps.push(step(
        "condition",
        session,
        WorkflowAction::wait(Condition::All(children)),
    ));
    spec.steps.push(step(
        "input",
        session,
        WorkflowAction::input(vec![b'x'; MAX_INPUT_BYTES + 1], RevisionGuard::default()),
    ));
    spec.steps.push(step(
        "subscription",
        session,
        WorkflowAction::subscribe(Condition::Exited, MAX_STEPS + 1),
    ));
    spec.max_concurrency = MAX_STEPS + 1;
    spec.max_steps_per_poll = MAX_STEPS + 1;
    spec.max_input_bytes_per_poll = MAX_INPUT_BYTES + 1;
    spec.max_output_bytes = MAX_OUTPUT_BYTES + 1;
    let limits = WorkflowLimits {
        max_steps: 2048,
        max_concurrency: 2048,
        max_steps_per_poll: 2048,
        max_input_bytes_per_poll: MAX_INPUT_BYTES + 1,
        max_output_bytes: MAX_OUTPUT_BYTES + 1,
        max_input_bytes: MAX_INPUT_BYTES + 1,
        max_dependencies_per_step: 2048,
        max_subscription_matches: MAX_STEPS + 1,
        max_condition_nodes: 2048,
        max_condition_depth: 34,
        max_condition_bytes: 8 * MAX_INPUT_BYTES,
        max_step_id_bytes: 129,
    };
    assert!(spec.validate().is_err());
    spec.validate_with_limits(&limits).unwrap();
    let reductions: [(&str, fn(&mut WorkflowLimits)); 12] = [
        ("steps", |limits| limits.max_steps = MAX_STEPS),
        ("concurrency", |limits| limits.max_concurrency = MAX_STEPS),
        ("poll steps", |limits| limits.max_steps_per_poll = MAX_STEPS),
        ("poll bytes", |limits| {
            limits.max_input_bytes_per_poll = MAX_INPUT_BYTES
        }),
        ("output", |limits| {
            limits.max_output_bytes = MAX_OUTPUT_BYTES
        }),
        ("input", |limits| limits.max_input_bytes = MAX_INPUT_BYTES),
        ("dependencies", |limits| {
            limits.max_dependencies_per_step = MAX_STEPS
        }),
        ("subscriptions", |limits| {
            limits.max_subscription_matches = MAX_STEPS
        }),
        ("condition nodes", |limits| {
            limits.max_condition_nodes = MAX_STEPS
        }),
        ("condition depth", |limits| limits.max_condition_depth = 32),
        ("condition data", |limits| {
            limits.max_condition_bytes = 4 * MAX_INPUT_BYTES
        }),
        ("ID bytes", |limits| limits.max_step_id_bytes = 128),
    ];
    for (name, reduce) in reductions {
        let mut reduced = limits;
        reduce(&mut reduced);
        assert!(spec.validate_with_limits(&reduced).is_err(), "{name}");
    }
    let workflow = Workflow::new_with_limits(&scheduler, spec, limits).unwrap();
    let effective = workflow.effective_config();
    assert_eq!(effective.limits, limits);
    assert_eq!(effective.max_concurrency, MAX_STEPS + 1);
    assert_eq!(effective.max_steps_per_poll, MAX_STEPS + 1);
    assert_eq!(effective.max_input_bytes_per_poll, MAX_INPUT_BYTES + 1);
    assert_eq!(effective.max_output_bytes, MAX_OUTPUT_BYTES + 1);
    assert_eq!(effective.timeout, Duration::from_secs(30));
    let reported: WorkflowEffectiveConfig =
        serde_json::from_value(serde_json::to_value(effective).unwrap()).unwrap();
    assert_eq!(&reported, effective);
    assert!(log.lock().unwrap().is_empty());
}

#[test]
fn restricted_host_limits_keep_graph_checks_and_atomic_input_admission() {
    let mut scheduler = Scheduler::default();
    let (session, log) = attached(&mut scheduler);
    let limits = WorkflowLimits {
        max_steps: 2,
        max_input_bytes: 0,
        max_output_bytes: 0,
        max_dependencies_per_step: 0,
        max_condition_bytes: 0,
        ..WorkflowLimits::default()
    };
    let mut spec = WorkflowSpec {
        steps: vec![step("capture", session, WorkflowAction::Capture)],
        max_output_bytes: 0,
        ..WorkflowSpec::default()
    };
    let mut workflow = Workflow::new_with_limits(&scheduler, spec.clone(), limits).unwrap();
    assert_eq!(
        complete(&mut workflow, &mut scheduler).status,
        WorkflowStatus::Succeeded
    );
    spec.steps[0].action = WorkflowAction::wait(Condition::Exited);
    assert!(Workflow::new_with_limits(&scheduler, spec.clone(), limits).is_err());
    spec.steps[0].action = WorkflowAction::input(b"never".to_vec(), RevisionGuard::default());
    assert!(Workflow::new_with_limits(&scheduler, spec.clone(), limits).is_err());
    spec.steps[0].action = WorkflowAction::Capture;
    spec.steps[0].dependencies.push("capture".into());
    assert!(spec.validate_with_limits(&limits).is_err());
    let mut graph_limits = limits;
    graph_limits.max_dependencies_per_step = 1;
    assert!(Workflow::new_with_limits(&scheduler, spec.clone(), graph_limits).is_err());
    spec.steps[0].dependencies[0] = "missing".into();
    assert!(Workflow::new_with_limits(&scheduler, spec.clone(), graph_limits).is_err());
    assert!(log.lock().unwrap().is_empty());
    let mut invalid_limits = limits;
    invalid_limits.max_steps_per_poll = 0;
    assert!(Workflow::new_with_limits(&scheduler, spec, invalid_limits).is_err());
}
