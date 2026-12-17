use super::*;

fn program(id: &'static [u8], state: ProgramState, progress: Option<u8>) -> Event<'static> {
    Event::Program {
        id,
        app: b"",
        state,
        kind: None,
        progress,
        title: b"",
        message: b"",
    }
}

#[test]
fn nested_task_reports_restore_ancestors_and_never_patch_another_scope() {
    let mut state = Intelligence::default();
    state.apply(Event::Agent(
        b"CodeAgent=parent;Status=running;TaskProgress=1/3;TaskList=b25lCnR3bw==",
    ));
    state.apply(Event::Context(
        b"start=remote;type=remote;targethost=server",
    ));
    assert!(!state.apply(Event::Agent(b"Status=error;TaskProgress=3/3")));
    assert_eq!(
        state
            .agent_in_context(None)
            .unwrap()
            .task_progress
            .unwrap()
            .percent(),
        Some(33)
    );
    state.apply(Event::Agent(
        b"CodeAgent=child;Status=awaiting-input;TaskProgress=0/2",
    ));
    assert_eq!(
        state.agent_in_context(Some("remote")).unwrap().status,
        Some(AgentStatus::AwaitingInput)
    );
    assert_eq!(
        state
            .agent_in_context(None)
            .unwrap()
            .task_list
            .as_ref()
            .unwrap(),
        &["one", "two"]
    );

    state.apply(Event::Context(b"start=tool;type=command"));
    state.apply(Event::Agent(
        b"CodeAgent=tool;Status=running;TaskProgress=1/1",
    ));
    state.apply(Event::Context(b"end=tool;status=0"));
    assert_eq!(state.snapshot().agent.unwrap().code_agent, "child");
    assert!(state.agent_in_context(Some("tool")).is_none());
    state.apply(Event::Agent(b"CodeAgent="));
    assert_eq!(state.snapshot().agent.unwrap().code_agent, "parent");
    assert!(!state.apply(Event::Agent(b"Status=finished")));
    state.apply(Event::Agent(b"CodeAgent=replacement;Status=running"));
    state.apply(Event::Context(b"end=remote"));
    assert_eq!(state.snapshot().agent.unwrap().code_agent, "parent");
    assert!(state.agent_in_context(Some("remote")).is_none());

    state.apply(Event::Context(b"start=again"));
    state.apply(Event::Agent(b"CodeAgent=child"));
    state.apply(Event::Reset);
    state.apply(Event::Context(b"end=again"));
    assert!(state.snapshot().agent.is_none());
    assert!(state.agent_in_context(None).is_none());
}

#[test]
fn auxiliary_prompts_and_nested_boundaries_do_not_retire_parent_reports() {
    let mut state = Intelligence::default();
    state.apply(Event::Context(b"start=outer;type=shell"));
    state.apply(Event::Agent(b"CodeAgent=parent;Status=running"));
    state.apply(program(b"parent", ProgramState::Working, None));
    state.apply(Event::Context(b"start=inner;type=shell"));
    state.apply(Event::Agent(b"CodeAgent=child;Status=running"));
    state.apply(program(b"child", ProgramState::Blocked, Some(12)));
    state.apply(program(b"result", ProgramState::Done, Some(100)));
    for kind in [
        ShellPromptKind::Right,
        ShellPromptKind::Continuation,
        ShellPromptKind::Secondary,
    ] {
        let mut prompt = shell(ShellPhase::PromptStart, None);
        if let Event::Shell { prompt_kind, .. } = &mut prompt {
            *prompt_kind = Some(kind);
        }
        state.apply(prompt);
        assert_eq!(state.snapshot().agent.unwrap().code_agent, "child");
        assert_eq!(state.snapshot().programs.len(), 3);
    }
    state.apply(shell(ShellPhase::CommandEnd, Some(0)));
    let snapshot = state.snapshot();
    assert_eq!(snapshot.agent.unwrap().code_agent, "parent");
    assert_eq!(
        snapshot
            .programs
            .iter()
            .map(|report| report.id.as_str())
            .collect::<Vec<_>>(),
        ["parent", "result"]
    );
    state.apply(program(b"orphan", ProgramState::Working, None));
    state.apply(Event::Context(b"end=inner"));
    let snapshot = state.snapshot();
    assert_eq!(snapshot.agent.unwrap().code_agent, "parent");
    assert_eq!(
        snapshot
            .programs
            .iter()
            .map(|report| report.id.as_str())
            .collect::<Vec<_>>(),
        ["parent", "result"]
    );
    state.apply(shell(ShellPhase::PromptStart, None));
    assert!(state.snapshot().agent.is_none());
    assert_eq!(state.snapshot().programs[0].id, "result");
    state.apply(Event::Acknowledge);
    assert!(state.snapshot().programs.is_empty());
}

#[test]
fn invalid_percentages_do_not_create_capability_evidence_or_replace_reports() {
    let mut state = Intelligence::default();
    let invalid = Event::Progress {
        state: ProgressSignalState::Set,
        progress: Some(101),
    };
    assert!(!state.apply(invalid));
    assert!(!state.apply(program(b"task", ProgramState::Working, Some(101))));
    assert_eq!(state.snapshot().capabilities, SignalCapabilities::default());
    assert_eq!(state.revision(), 0);
    state.apply(Event::Progress {
        state: ProgressSignalState::Indeterminate,
        progress: None,
    });
    state.apply(program(b"task", ProgramState::Working, Some(100)));
    let before = state.snapshot();
    assert!(!state.apply(invalid));
    assert!(!state.apply(program(b"task", ProgramState::Error, Some(255))));
    assert_eq!(state.snapshot(), before);
    assert_eq!(before.progress.unwrap().progress, None);
    assert_eq!(before.capabilities.progress, CapabilityEvidence::Observed);
    assert_eq!(
        before.capabilities.program_status,
        CapabilityEvidence::Observed
    );
    assert_eq!(
        AgentTaskProgress {
            done: u32::MAX,
            total: u32::MAX
        }
        .percent(),
        Some(100)
    );
    assert_eq!(AgentTaskProgress { done: 0, total: 0 }.percent(), None);
    assert_eq!(AgentTaskProgress { done: 2, total: 1 }.percent(), None);
}

#[test]
fn remote_lookup_requires_an_explicit_type_and_retains_missing_metadata() {
    let mut state = Intelligence::default();
    state.apply(Event::Context(
        b"start=local;type=shell;hostname=not-remote;targethost=also-not-proof",
    ));
    assert!(state.snapshot().remote_context().is_none());
    state.apply(Event::Context(
        b"start=ssh;type=remote;targethost=server;targetuser=operator;cmdline=private-token",
    ));
    state.apply(Event::Context(
        b"start=container;type=container;container=builder",
    ));
    state.apply(Event::Context(b"start=shell;type=shell"));
    let snapshot = state.snapshot();
    assert_eq!(snapshot.active_context().unwrap().id, "shell");
    assert_eq!(snapshot.remote_context().unwrap().id, "ssh");
    assert_eq!(
        snapshot.remote_context().unwrap().target_user.as_deref(),
        Some("operator")
    );
    assert_eq!(snapshot.active_context().unwrap().hostname, None);
    assert!(snapshot.context("SHELL").is_none());
    assert!(snapshot.context("shell").is_some());
    assert!(
        !serde_json::to_string(&state.signal_transitions(0))
            .unwrap()
            .contains("private-token")
    );
    state.apply(Event::Context(b"end=ssh"));
    assert_eq!(state.snapshot().active_context().unwrap().id, "local");
    assert!(state.snapshot().remote_context().is_none());
}

#[cfg(feature = "session")]
#[test]
fn native_nested_reports_retire_child_evidence_without_private_commands() {
    let mut session = replay();
    let reports = concat!(
        "\x1b]3008;start=remote;type=remote;targethost=server;cmdline=private-command\x07",
        "\x1b]26;CodeAgent=parent;Status=running;TaskProgress=1/2;MethodResume=cHJpdmF0ZS1hY3Rpb24=\x07",
        "\x1b]7501;state=working:id=parent\x07",
        "\x1b]3008;start=child;type=shell\x07",
        "\x1b]26;CodeAgent=child;Status=awaiting-approval;TaskProgress=0/1\x07",
        "\x1b]7501;state=blocked:kind=permission:id=child\x07",
        "\x1b]9;4;3\x07",
        "\x1b]133;A;k=c\x07",
    );
    for chunk in reports.as_bytes().chunks(2) {
        session.feed(chunk).unwrap();
    }
    let state = session.intelligence();
    assert_eq!(state.agent.unwrap().code_agent, "child");
    assert_eq!(state.programs.len(), 2);
    session
        .feed(b"\x1b]133;D;0\x07\x1b]3008;end=child\x07")
        .unwrap();
    let state = session.intelligence();
    let agent = state.agent.as_ref().unwrap();
    assert_eq!(agent.context_id.as_deref(), Some("remote"));
    assert_eq!(agent.status, Some(AgentStatus::Running));
    assert_eq!(agent.task_progress.unwrap().percent(), Some(50));
    assert_eq!(state.programs[0].id, "parent");
    assert!(state.progress.is_none());
    assert_eq!(
        state.capabilities.agent_metadata,
        CapabilityEvidence::Observed
    );
    assert_eq!(
        state.capabilities.execution_context,
        CapabilityEvidence::Observed
    );
    let retained = serde_json::to_string(&(state, session.signal_transitions(0))).unwrap();
    assert!(!retained.contains("private-command"));
    assert!(!retained.contains("private-action"));
    assert!(!retained.contains("cHJpdmF0ZS1hY3Rpb24="));
}

#[test]
fn program_relationships_and_inheritance_stay_in_the_reported_scope() {
    let mut state = Intelligence::default();
    state.apply(Event::Program {
        id: b"",
        app: b"outer",
        state: ProgramState::Working,
        kind: None,
        progress: None,
        title: b"",
        message: b"",
    });
    state.apply(Event::Context(b"start=remote;type=remote"));
    state.apply(Event::Context(b"start=container;type=container"));
    state.apply(program(b"build/test", ProgramState::Blocked, Some(50)));
    let snapshot = state.snapshot();
    let child = snapshot
        .programs
        .iter()
        .find(|record| record.id == "build/test")
        .unwrap();
    assert_eq!(child.context_id.as_deref(), Some("container"));
    assert!(child.app.is_empty());
    assert!(snapshot.parent_program("build/test").is_none());
    assert_eq!(snapshot.parent_context("container").unwrap().id, "remote");
    assert!(snapshot.context_ancestors("missing").is_none());
    state.apply(Event::Program {
        id: b"build",
        app: b"builder",
        state: ProgramState::Working,
        kind: None,
        progress: None,
        title: b"",
        message: b"",
    });
    let snapshot = state.snapshot();
    assert_eq!(snapshot.parent_program("build/test").unwrap().id, "build");
    let child = snapshot
        .programs
        .iter()
        .find(|record| record.id == "build/test")
        .unwrap();
    assert_eq!(child.app, "builder");
    assert!(child.app_inherited);
    assert!(
        state
            .signal_transitions(0)
            .transitions
            .iter()
            .any(|transition| {
                matches!(&transition.kind, SignalTransitionKind::Program { context_id, .. }
            if context_id.as_deref() == Some("container"))
            })
    );
    state.apply(Event::Context(b"end=remote"));
    assert_eq!(state.snapshot().programs.len(), 1);
    assert_eq!(state.snapshot().programs[0].context_id, None);
}

#[test]
fn explicit_agent_reports_round_trip_without_control_injection() {
    let report = AgentReport {
        code_agent: "worker",
        session_id: Some("session;with=delimiters"),
        status: Some(AgentStatus::AwaitingInput),
        task_progress: Some(AgentTaskProgress { done: 2, total: 3 }),
        detail: Some("question;Status=finished"),
    };
    let encoded = report.encode_osc26().unwrap();
    let mut state = Intelligence::default();
    assert!(state.apply(Event::Agent(encoded[5..encoded.len() - 2].as_bytes())));
    let metadata = state.snapshot().agent.unwrap();
    assert_eq!(metadata.status, report.status);
    assert_eq!(metadata.session_id.as_deref(), report.session_id);
    assert_eq!(metadata.detail.as_deref(), report.detail);
    assert_eq!(metadata.task_progress, report.task_progress);
    assert_eq!(metadata.task_progress_revision, state.revision());
    assert!(matches!(
        AgentReport {
            code_agent: "worker;Status=finished",
            ..report
        }
        .encode_osc26(),
        Err(AgentReportError::InvalidAgent)
    ));
    assert!(matches!(
        AgentReport {
            detail: Some("unsafe\x1b]26;CodeAgent="),
            ..report
        }
        .encode_osc26(),
        Err(AgentReportError::InvalidText)
    ));
    assert!(matches!(
        AgentReport {
            task_progress: Some(AgentTaskProgress { done: 2, total: 1 }),
            ..report
        }
        .encode_osc26(),
        Err(AgentReportError::InvalidTaskProgress)
    ));
    let progress_revision = metadata.task_progress_revision;
    state.apply(Event::Agent(b"Status=running"));
    assert_eq!(
        state.snapshot().agent.unwrap().task_progress_revision,
        progress_revision
    );
    state.apply(Event::Agent(b"TaskProgress=2/3"));
    assert!(state.snapshot().agent.unwrap().task_progress_revision > progress_revision);
}

#[cfg(feature = "session")]
#[test]
fn agent_report_limit_matches_native_osc_capture() {
    let limit = crate::intelligence::OSC_CONTENT_LIMIT - "26;Version=1;CodeAgent=".len();
    let name = "a".repeat(limit + 3);
    let report = AgentReport {
        code_agent: &name[..limit],
        session_id: None,
        status: None,
        task_progress: None,
        detail: None,
    };
    let mut session = crate::Session::replay(Default::default()).unwrap();
    session
        .feed(report.encode_osc26().unwrap().as_bytes())
        .unwrap();
    assert_eq!(
        session.intelligence().agent.unwrap().code_agent,
        report.code_agent
    );
    for extra in 1..=3 {
        let oversized = AgentReport {
            code_agent: &name[..limit + extra],
            ..report
        };
        assert_eq!(oversized.encode_osc26(), Err(AgentReportError::TooLarge));
    }
}

#[test]
fn protocol_discovery_does_not_invent_child_support() {
    let mut state = Intelligence::default();
    assert!(SIGNAL_PROTOCOLS.iter().all(|protocol| {
        state.capabilities().evidence(*protocol) == CapabilityEvidence::Unknown
    }));
    state.apply(Event::Agent(b"CodeAgent=worker"));
    assert_eq!(
        state.capabilities().evidence(SignalProtocol::Osc26),
        CapabilityEvidence::Observed
    );
    assert_eq!(
        state.capabilities().evidence(SignalProtocol::Osc7501),
        CapabilityEvidence::Unknown
    );
    assert_eq!(
        ShellIntegration::for_executable("/usr/bin/fish"),
        Some(ShellIntegration::Fish)
    );
    assert_eq!(ShellIntegration::for_executable("/bin/sh"), None);
    assert_eq!(ShellIntegration::for_executable("fish --interactive"), None);
}
