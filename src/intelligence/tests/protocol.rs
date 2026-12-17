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

#[test]
fn application_reports_preserve_explicit_fields_and_reject_lossy_input() {
    let mut report = ProgramReport::new("worker/question", ProgramState::Blocked);
    report.app = "worker";
    report.kind = Some(BlockedKind::Question);
    report.progress = Some(40);
    report.title = "Question:state=done";
    report.message = "Choose; next=task";
    let mut state = Intelligence::default();
    state.apply(Event::Context(b"start=app;type=app"));
    assert!(state.apply(report.event().unwrap()));
    let snapshot = state.snapshot();
    let observed = snapshot.program_in_context(report.id, Some("app")).unwrap();
    assert_eq!(observed.kind, Some(BlockedKind::Question));
    assert_eq!(observed.progress, Some(40));
    assert_eq!(observed.title, report.title);
    assert_eq!(observed.message, report.message);
    assert!(snapshot.program_in_context(report.id, None).is_none());

    report.id = "worker/:state=done";
    assert_eq!(report.encode_osc7501(), Err(ProgramReportError::InvalidId));
    report.id = "worker/question";
    report.app = "worker:state=done";
    assert_eq!(report.encode_osc7501(), Err(ProgramReportError::InvalidApp));
    report.app = "worker";
    report.message = "answer\x1b]7501;state=done";
    assert_eq!(
        report.encode_osc7501(),
        Err(ProgramReportError::InvalidText)
    );
    report.message = "answer";
    report.state = ProgramState::Done;
    assert_eq!(
        report.encode_osc7501(),
        Err(ProgramReportError::InvalidStateFields)
    );
    report.kind = None;
    report.progress = None;
    assert!(state.apply(report.event().unwrap()));
    assert_eq!(state.snapshot().programs[0].state, ProgramState::Done);
    assert_eq!(
        ProgramReport::encode_clear_osc7501("worker//question"),
        Err(ProgramReportError::InvalidId)
    );
}

#[test]
fn extended_agent_reports_preserve_metadata_without_refreshing_status() {
    let report = AgentReport {
        code_agent: "worker",
        session_id: Some("task-session"),
        status: Some(AgentStatus::AwaitingInput),
        task_progress: Some(AgentTaskProgress { done: 1, total: 2 }),
        detail: None,
    };
    let mut metadata = AgentReportMetadata::default();
    metadata.session_title = Some("Task;Status=finished");
    metadata.project_folder = Some("/project");
    metadata.work_tree = Some("/project/work");
    metadata.mode = Some("interactive");
    metadata.task_list = Some("one;Status=finished\ntwo");
    let mut state = Intelligence::default();
    let sequence = report.encode_osc26_with_metadata(&metadata).unwrap();
    state.apply(Event::Agent(sequence[5..sequence.len() - 2].as_bytes()));
    #[cfg(feature = "session")]
    {
        let mut native = replay();
        for chunk in sequence.as_bytes().chunks(7) {
            native.feed(chunk).unwrap();
        }
        let observed = native.intelligence().agent.unwrap();
        let mut expected = state.snapshot().agent.unwrap();
        // Revisions are observer-local; native also samples VT modes.
        expected.status_revision = observed.status_revision;
        expected.task_progress_revision = observed.task_progress_revision;
        assert_eq!(observed, expected);
    }
    let original = state.snapshot().agent.unwrap();
    assert_eq!(original.session_title.as_deref(), metadata.session_title);
    assert_eq!(original.project_folder.as_deref(), metadata.project_folder);
    assert_eq!(original.work_tree.as_deref(), metadata.work_tree);
    assert_eq!(original.mode.as_deref(), metadata.mode);
    assert_eq!(original.task_list.unwrap(), ["one;Status=finished", "two"]);
    assert_eq!(original.status, Some(AgentStatus::AwaitingInput));

    metadata.session_title = Some("");
    metadata.task_list = Some("");
    let sequence = AgentReport {
        status: None,
        task_progress: None,
        ..report
    }
    .encode_osc26_with_metadata(&metadata)
    .unwrap();
    state.apply(Event::Agent(sequence[5..sequence.len() - 2].as_bytes()));
    let current = state.snapshot().agent.unwrap();
    assert_eq!(current.session_title, None);
    assert_eq!(current.task_list, None);
    assert_eq!(current.status_revision, original.status_revision);
    assert_eq!(
        current.task_progress_revision,
        original.task_progress_revision
    );

    metadata.task_list = Some("unsafe\rtask");
    assert_eq!(
        report.encode_osc26_with_metadata(&metadata),
        Err(AgentReportError::InvalidText)
    );
    let too_many_tasks = "\n".repeat(256);
    metadata.task_list = Some(&too_many_tasks);
    assert_eq!(
        report.encode_osc26_with_metadata(&metadata),
        Err(AgentReportError::InvalidText)
    );
    metadata.task_list = None;
    let large = "a".repeat(DISPLAY_BYTES);
    metadata.session_title = Some(&large);
    metadata.project_folder = Some(&large);
    metadata.work_tree = Some(&large);
    assert_eq!(
        report.encode_osc26_with_metadata(&metadata),
        Err(AgentReportError::TooLarge)
    );
}

#[cfg(feature = "session")]
#[test]
fn application_report_encoders_match_native_and_standalone_evidence() {
    let mut session = replay();
    let mut standalone = Intelligence::default();
    session.feed(b"\x1b]3008;start=app;type=app\x07").unwrap();
    standalone.apply(Event::Context(b"start=app;type=app"));
    let title = "x".repeat(192);
    let message = "y".repeat(2048);
    for state in [
        ProgramState::Idle,
        ProgramState::Working,
        ProgramState::Blocked,
        ProgramState::Done,
        ProgramState::Error,
    ] {
        let mut report = ProgramReport::new("worker/task", state);
        report.app = "worker";
        report.title = &title;
        report.message = &message;
        if state == ProgramState::Blocked {
            report.kind = Some(BlockedKind::Permission);
            report.progress = Some(100);
        }
        let sequence = report.encode_osc7501().unwrap();
        for chunk in sequence.as_bytes().chunks(17) {
            session.feed(chunk).unwrap();
        }
        standalone.apply(report.event().unwrap());
        assert_eq!(
            session.intelligence().programs,
            standalone.snapshot().programs
        );
    }
    let oversized_title = "x".repeat(193);
    let mut report = ProgramReport::new("", ProgramState::Idle);
    report.title = &oversized_title;
    assert_eq!(report.encode_osc7501(), Err(ProgramReportError::TooLarge));
    let oversized_message = "x".repeat(2049);
    report.title = "";
    report.message = &oversized_message;
    assert_eq!(report.event().unwrap_err(), ProgramReportError::TooLarge);
    session
        .feed(
            ProgramReport::encode_clear_osc7501("worker")
                .unwrap()
                .as_bytes(),
        )
        .unwrap();
    standalone.apply(Event::ClearProgram(b"worker"));
    assert_eq!(
        session.intelligence().programs,
        standalone.snapshot().programs
    );
    assert!(session.intelligence().programs.is_empty());
}
