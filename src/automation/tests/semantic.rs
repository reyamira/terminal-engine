use super::*;
use crate::automation::SignalCondition;

fn signal_wait(scheduler: &Scheduler, id: SessionId, signal: SignalCondition) -> Wait {
    Wait::new(
        scheduler,
        id,
        Condition::SignalState(signal),
        Duration::from_secs(1),
    )
    .unwrap()
}

#[test]
fn identified_completion_excludes_other_commands_and_unverified_ends() {
    let mut scheduler = Scheduler::default();
    let id = attached(&mut scheduler);
    feed(&mut scheduler, id, b"\x1b]133;C\x07");
    let first = scheduler
        .session(id)
        .unwrap()
        .active_command()
        .unwrap()
        .id
        .0;
    let wait = signal_wait(
        &scheduler,
        id,
        SignalCondition::IdentifiedCommandCompleted {
            command_id: first,
            exit_code: Some(7),
        },
    );
    // A new prompt closes an incomplete record without proving completion.
    feed(
        &mut scheduler,
        id,
        b"\x1b]133;A\x07\x1b]133;C\x07\x1b]133;D;7\x07",
    );
    assert!(matches!(wait.poll(&scheduler), Ok(Poll::Pending { .. })));
    let second = scheduler
        .session(id)
        .unwrap()
        .last_completed_command()
        .unwrap()
        .id
        .0;
    matched(
        &signal_wait(
            &scheduler,
            id,
            SignalCondition::IdentifiedCommandCompleted {
                command_id: second,
                exit_code: Some(7),
            },
        ),
        &scheduler,
    );
    feed(&mut scheduler, id, b"\x1b]133;D;7\x07");
    let unverified = scheduler
        .session(id)
        .unwrap()
        .last_completed_command()
        .unwrap()
        .id
        .0;
    let condition = Condition::Not(Box::new(Condition::SignalState(
        SignalCondition::IdentifiedCommandCompleted {
            command_id: unverified,
            exit_code: Some(0),
        },
    )));
    let wait = Wait::new(&scheduler, id, condition, Duration::from_secs(1)).unwrap();
    assert!(matches!(wait.poll(&scheduler), Ok(Poll::Pending { .. })));
}

#[test]
fn command_identity_and_status_require_fresh_verified_evidence() {
    let mut scheduler = Scheduler::default();
    let id = attached(&mut scheduler);
    feed(&mut scheduler, id, b"\x1b]133;C\x07");
    let command = scheduler
        .session(id)
        .unwrap()
        .active_command()
        .unwrap()
        .id
        .0;
    let condition = SignalCondition::IdentifiedCommandCompleted {
        command_id: command,
        exit_code: Some(0),
    };
    let wait = Wait::after_input(
        &mut scheduler,
        id,
        Condition::SignalState(condition.clone()),
        Duration::from_secs(1),
        |session| session.send(b"continue\r"),
    )
    .unwrap();
    feed(&mut scheduler, id, b"unrelated output");
    assert!(matches!(wait.poll(&scheduler), Ok(Poll::Pending { .. })));
    feed(&mut scheduler, id, b"\x1b]133;D\x07");
    assert!(matches!(wait.poll(&scheduler), Ok(Poll::Pending { .. })));
    let negated = Wait::new(
        &scheduler,
        id,
        Condition::Not(Box::new(Condition::SignalState(condition))),
        Duration::from_secs(1),
    )
    .unwrap();
    assert!(matches!(negated.poll(&scheduler), Ok(Poll::Pending { .. })));
    matched(
        &signal_wait(
            &scheduler,
            id,
            SignalCondition::IdentifiedCommandCompleted {
                command_id: command,
                exit_code: None,
            },
        ),
        &scheduler,
    );
}

#[test]
fn fresh_prompt_excludes_stale_and_same_read_replaced_prompts() {
    let mut scheduler = Scheduler::default();
    let id = attached(&mut scheduler);
    feed(&mut scheduler, id, b"\x1b]133;A\x07\x1b]133;B\x07");
    let wait = Wait::after_input(
        &mut scheduler,
        id,
        Condition::SignalState(SignalCondition::FreshPrompt),
        Duration::from_secs(1),
        |session| session.send(b"go\r"),
    )
    .unwrap();
    feed(&mut scheduler, id, b"output");
    assert!(matches!(wait.poll(&scheduler), Ok(Poll::Pending { .. })));
    feed(
        &mut scheduler,
        id,
        b"\x1b]133;A\x07\x1b]133;B\x07\x1b]133;C\x07",
    );
    assert!(matches!(wait.poll(&scheduler), Ok(Poll::Pending { .. })));
    for bytes in [
        b"\x1b]133;A\x07\x1b]133;A;k=c\x07\x1b]133;B\x07".as_slice(),
        b"\x1b]133;A\x07\x1b]133;A;k=s\x07\x1b]133;B\x07",
        b"\x1b]133;A\x07\x1b]633;E;command\x07",
    ] {
        feed(&mut scheduler, id, bytes);
        assert!(matches!(wait.poll(&scheduler), Ok(Poll::Pending { .. })));
    }
    feed(
        &mut scheduler,
        id,
        b"\x1b]133;D;0\x07\x1b]133;A\x07\x1b]133;B\x07",
    );
    matched(&wait, &scheduler);
}

#[test]
fn primary_prompt_state_requires_evidence_through_input_phases() {
    let mut scheduler = Scheduler::default();
    let id = attached(&mut scheduler);
    scheduler
        .with_session(id, |session| session.set_semantic_timeline_capacity(1))
        .unwrap();
    let wait = signal_wait(&scheduler, id, SignalCondition::FreshPrompt);
    for bytes in [
        b"\x1b]133;B\x07".as_slice(),
        b"\x1b]133;A;k=c\x07\x1b]133;B\x07",
        b"\x1b]633;E;command\x07",
        b"\x1b]133;A\x07\x1b]633;B\x07",
    ] {
        feed(&mut scheduler, id, bytes);
        assert!(matches!(wait.poll(&scheduler), Ok(Poll::Pending { .. })));
    }
    for bytes in [
        b"\x1b]133;A\x07\x1b]133;B\x07".as_slice(),
        b"\x1b]633;A\x07\x1b]633;E;command\x07",
    ] {
        feed(&mut scheduler, id, bytes);
        // Neither eviction nor disabled capture can remove current primary evidence.
        feed(&mut scheduler, id, b"\x1b]0;one\x07\x1b]0;two\x07");
        matched(&wait, &scheduler);
        scheduler
            .with_session(id, |session| session.set_semantic_timeline_capacity(0))
            .unwrap();
        matched(&wait, &scheduler);
    }
    for bytes in [
        b"\x1b]633;C\x07\x1b]633;B\x07".as_slice(),
        b"\x1b]133;A\x07\x1b]133;D;0\x07\x1b]133;B\x07",
        b"\x1b]133;A\x07\x1bc\x1b]133;B\x07",
    ] {
        feed(&mut scheduler, id, bytes);
        assert!(matches!(wait.poll(&scheduler), Ok(Poll::Pending { .. })));
    }
}

#[test]
fn progress_removal_does_not_prove_completion_or_negated_completion() {
    let mut scheduler = Scheduler::default();
    let id = attached(&mut scheduler);
    let current = Wait::after_input(
        &mut scheduler,
        id,
        Condition::SignalState(SignalCondition::ProgressCompleted),
        Duration::from_secs(1),
        |session| session.send(b"go\r"),
    )
    .unwrap();
    let negated = Wait::new(
        &scheduler,
        id,
        Condition::Not(Box::new(Condition::SignalState(
            SignalCondition::ProgressCompleted,
        ))),
        Duration::from_secs(1),
    )
    .unwrap();
    feed(&mut scheduler, id, b"\x1b]9;4;1;100\x07\x1b]9;4;0\x07");
    assert!(matches!(current.poll(&scheduler), Ok(Poll::Pending { .. })));
    assert!(matches!(negated.poll(&scheduler), Ok(Poll::Pending { .. })));
    let transient = Wait::new(
        &scheduler,
        id,
        Condition::SignalAfter {
            after_revision: 0,
            signal: SignalCondition::ProgressCompleted,
        },
        Duration::from_secs(1),
    )
    .unwrap();
    matched(&transient, &scheduler);
    feed(&mut scheduler, id, b"\x1b]9;4;2;100\x07");
    assert!(matches!(current.poll(&scheduler), Ok(Poll::Pending { .. })));
    feed(&mut scheduler, id, b"\x1b]9;4;1;100\x07");
    matched(&current, &scheduler);
}

#[test]
fn agent_input_wait_needs_fresh_explicit_status_not_idle_or_visible_text() {
    let mut scheduler = Scheduler::default();
    let id = attached(&mut scheduler);
    feed(
        &mut scheduler,
        id,
        b"\x1b]26;CodeAgent=codex;Status=awaiting-input\x07",
    );
    let wait = Wait::after_input(
        &mut scheduler,
        id,
        Condition::SignalState(SignalCondition::AgentStatus {
            code_agent: Some("codex".into()),
            status: crate::AgentStatus::AwaitingInput,
        }),
        Duration::from_secs(1),
        |session| session.send(b"go\r"),
    )
    .unwrap();
    feed(&mut scheduler, id, b"awaiting-input");
    assert!(matches!(wait.poll(&scheduler), Ok(Poll::Pending { .. })));
    feed(&mut scheduler, id, b"\x1b]26;Status=running\x07");
    assert!(matches!(wait.poll(&scheduler), Ok(Poll::Pending { .. })));
    feed(
        &mut scheduler,
        id,
        b"\x1b]26;Status=awaiting-input\x07\x1b]26;Status=running\x07",
    );
    assert!(matches!(wait.poll(&scheduler), Ok(Poll::Pending { .. })));
    feed(&mut scheduler, id, b"\x1b]26;Status=awaiting-input\x07");
    matched(&wait, &scheduler);
}

#[test]
fn restored_parent_reports_do_not_satisfy_fresh_interactive_waits() {
    let mut scheduler = Scheduler::default();
    let id = attached(&mut scheduler);
    feed(
        &mut scheduler,
        id,
        concat!(
            "\x1b]26;CodeAgent=parent;Status=awaiting-input\x07",
            "\x1b]9;4;1;100\x07",
        )
        .as_bytes(),
    );
    let agent = Wait::after_input(
        &mut scheduler,
        id,
        Condition::SignalState(SignalCondition::AgentStatus {
            code_agent: Some("parent".into()),
            status: crate::AgentStatus::AwaitingInput,
        }),
        Duration::from_secs(1),
        |session| session.send(b"go\r"),
    )
    .unwrap();
    let progress = Wait::after_input(
        &mut scheduler,
        id,
        Condition::SignalState(SignalCondition::ProgressCompleted),
        Duration::from_secs(1),
        |session| session.send(b"go\r"),
    )
    .unwrap();
    feed(
        &mut scheduler,
        id,
        concat!(
            "\x1b]3008;start=child;type=app\x07",
            "\x1b]26;CodeAgent=child;Status=running\x07",
            "\x1b]9;4;1;100\x07\x1b]9;4;0\x07",
            "\x1b]3008;end=child\x07",
        )
        .as_bytes(),
    );
    assert!(matches!(agent.poll(&scheduler), Ok(Poll::Pending { .. })));
    assert!(matches!(
        progress.poll(&scheduler),
        Ok(Poll::Pending { .. })
    ));
    feed(
        &mut scheduler,
        id,
        b"\x1b]26;Status=awaiting-input\x07\x1b]9;4;1;100\x07",
    );
    matched(&agent, &scheduler);
    matched(&progress, &scheduler);
}

#[test]
fn scoped_readiness_never_uses_another_contexts_program_or_progress() {
    let mut scheduler = Scheduler::default();
    let id = attached(&mut scheduler);
    let ready = SignalCondition::ProgramInContext {
        id: "tool".into(),
        context_id: Some("container".into()),
        state: crate::ProgramState::Idle,
        kind: None,
        progress: None,
    };
    let program = signal_wait(&scheduler, id, ready);
    let progress = signal_wait(
        &scheduler,
        id,
        SignalCondition::ProgressInContext {
            context_id: Some("container".into()),
            state: crate::ProgressSignalState::Set,
            at_least: Some(100),
        },
    );
    feed(
        &mut scheduler,
        id,
        b"\x1b]7501;state=idle:id=tool\x07\x1b]9;4;1;100\x07",
    );
    assert!(matches!(program.poll(&scheduler), Ok(Poll::Pending { .. })));
    assert!(matches!(
        progress.poll(&scheduler),
        Ok(Poll::Pending { .. })
    ));
    feed(
        &mut scheduler,
        id,
        b"\x1b]3008;start=container;type=container\x07",
    );
    assert!(matches!(program.poll(&scheduler), Ok(Poll::Pending { .. })));
    feed(
        &mut scheduler,
        id,
        b"\x1b]7501;state=idle:id=tool\x07\x1b]9;4;1;100\x07",
    );
    matched(&program, &scheduler);
    matched(&progress, &scheduler);
    feed(&mut scheduler, id, b"\x1b]3008;end=container\x07");
    assert!(matches!(program.poll(&scheduler), Ok(Poll::Pending { .. })));
    assert!(matches!(
        progress.poll(&scheduler),
        Ok(Poll::Pending { .. })
    ));
}

#[test]
fn agent_task_waits_require_fresh_counts_from_the_selected_scope() {
    let mut scheduler = Scheduler::default();
    let id = attached(&mut scheduler);
    feed(
        &mut scheduler,
        id,
        b"\x1b]26;CodeAgent=worker;TaskProgress=1/1\x07",
    );
    let task = Wait::after_input(
        &mut scheduler,
        id,
        Condition::SignalState(SignalCondition::AgentTaskProgress {
            code_agent: Some("worker".into()),
            context_id: None,
            at_least: 100,
        }),
        Duration::from_secs(1),
        |session| session.send(b"next\r"),
    )
    .unwrap();
    feed(
        &mut scheduler,
        id,
        b"\x1b]26;Status=finished;Detail=dGV4dA==\x07",
    );
    assert!(matches!(task.poll(&scheduler), Ok(Poll::Pending { .. })));
    feed(
        &mut scheduler,
        id,
        concat!(
            "\x1b]3008;start=remote;type=remote\x07",
            "\x1b]26;CodeAgent=worker;Status=awaiting-input;TaskProgress=1/1\x07",
        )
        .as_bytes(),
    );
    let root_status = signal_wait(
        &scheduler,
        id,
        SignalCondition::AgentStatusInContext {
            code_agent: Some("worker".into()),
            context_id: None,
            status: crate::AgentStatus::AwaitingInput,
        },
    );
    assert!(matches!(
        root_status.poll(&scheduler),
        Ok(Poll::Pending { .. })
    ));
    assert!(matches!(task.poll(&scheduler), Ok(Poll::Pending { .. })));
    feed(&mut scheduler, id, b"\x1b]3008;end=remote\x07");
    assert!(matches!(task.poll(&scheduler), Ok(Poll::Pending { .. })));
    feed(
        &mut scheduler,
        id,
        b"\x1b]26;TaskProgress=1/1;Status=awaiting-input\x07",
    );
    matched(&task, &scheduler);
    matched(&root_status, &scheduler);
}

#[test]
fn explicit_cursor_waits_preserve_unknown_and_require_relevant_current_reports() {
    let mut scheduler = Scheduler::default();
    let id = attached(&mut scheduler);
    feed(
        &mut scheduler,
        id,
        b"\x1b]26;CodeAgent=worker;Status=awaiting-input\x07",
    );
    let cursor = scheduler.session(id).unwrap().activity_revisions().1;
    let status = SignalCondition::AgentStatusInContext {
        code_agent: Some("worker".into()),
        context_id: None,
        status: crate::AgentStatus::AwaitingInput,
    };
    let ready = Wait::new(
        &scheduler,
        id,
        status.clone().current_after(cursor),
        Duration::from_secs(1),
    )
    .unwrap();
    let not_running = Wait::new(
        &scheduler,
        id,
        Condition::Fresh {
            after_revision: cursor,
            condition: Box::new(Condition::All(vec![
                Condition::SignalState(status),
                Condition::Not(Box::new(Condition::Any(vec![Condition::SignalState(
                    SignalCondition::AgentStatus {
                        code_agent: Some("worker".into()),
                        status: crate::AgentStatus::Running,
                    },
                )]))),
            ])),
        },
        Duration::from_secs(1),
    )
    .unwrap();
    feed(
        &mut scheduler,
        id,
        b"\x1b]26;Detail=bWV0YWRhdGE=\x07\x1b]9;4;1;100\x07",
    );
    assert!(matches!(ready.poll(&scheduler), Ok(Poll::Pending { .. })));
    assert!(matches!(
        not_running.poll(&scheduler),
        Ok(Poll::Pending { .. })
    ));
    feed(
        &mut scheduler,
        id,
        b"\x1b]26;Status=awaiting-input\x07\x1b]26;Status=running\x07",
    );
    assert!(matches!(ready.poll(&scheduler), Ok(Poll::Pending { .. })));
    feed(&mut scheduler, id, b"\x1b]26;Status=awaiting-input\x07");
    matched(&ready, &scheduler);
    matched(&not_running, &scheduler);
}

#[test]
fn fresh_application_response_cannot_borrow_another_scopes_report() {
    let mut scheduler = Scheduler::default();
    let id = attached(&mut scheduler);
    let mut report = crate::ProgramReport::new("worker", crate::ProgramState::Idle);
    feed(
        &mut scheduler,
        id,
        report.encode_osc7501().unwrap().as_bytes(),
    );
    let response = SignalCondition::ProgramInContext {
        id: "worker".into(),
        context_id: None,
        state: crate::ProgramState::Done,
        kind: None,
        progress: None,
    };
    let wait = Wait::after_input(
        &mut scheduler,
        id,
        Condition::SignalState(response.clone()),
        Duration::from_secs(1),
        |session| session.send(b"answer\r"),
    )
    .unwrap();
    let not_done = Wait::after_input(
        &mut scheduler,
        id,
        Condition::Not(Box::new(Condition::SignalState(response))),
        Duration::from_secs(1),
        |session| session.send(b"answer\r"),
    )
    .unwrap();
    feed(
        &mut scheduler,
        id,
        b"\x1b]3008;start=child;type=app\x07\x1b]7501;state=done:id=worker\x07",
    );
    // A later replacement in the root is the current reporter, not the child.
    feed(&mut scheduler, id, b"\x1b]3008;end=child\x07");
    let cursor = scheduler.session(id).unwrap().activity_revisions().1;
    let root = Wait::new(
        &scheduler,
        id,
        SignalCondition::ProgramInContext {
            id: "worker".into(),
            context_id: None,
            state: crate::ProgramState::Done,
            kind: None,
            progress: None,
        }
        .current_after(cursor),
        Duration::from_secs(1),
    )
    .unwrap();
    assert!(matches!(root.poll(&scheduler), Ok(Poll::Pending { .. })));
    assert!(matches!(wait.poll(&scheduler), Ok(Poll::Pending { .. })));
    assert!(matches!(
        not_done.poll(&scheduler),
        Ok(Poll::Pending { .. })
    ));
    report.state = crate::ProgramState::Working;
    feed(
        &mut scheduler,
        id,
        report.encode_osc7501().unwrap().as_bytes(),
    );
    assert!(matches!(wait.poll(&scheduler), Ok(Poll::Pending { .. })));
    assert!(matches!(root.poll(&scheduler), Ok(Poll::Pending { .. })));
    matched(&not_done, &scheduler);
    report.state = crate::ProgramState::Done;
    feed(
        &mut scheduler,
        id,
        report.encode_osc7501().unwrap().as_bytes(),
    );
    matched(&wait, &scheduler);
    matched(&root, &scheduler);
}
