use super::*;

#[test]
fn osc633_boundaries_preserve_provenance_without_command_secrets() {
    let mut session = replay();
    assert_eq!(
        session.intelligence().capabilities.osc633,
        CapabilityEvidence::Unknown
    );
    session
        .feed(b"\x1b]633;A\x07\x1b]633;B\x07\x1b]633;E;private-token\\x3bvalue;private-nonce\x07")
        .unwrap();
    assert!(session.last_command().is_none());
    assert!(session.at_prompt().unwrap());
    session.feed(b"\x1b]633;C\x07").unwrap();
    let command = session.last_command().unwrap();
    assert!(!session.at_prompt().unwrap());
    assert!(session.intelligence().shell.unwrap().command_reported);
    session
        .feed(b"\x1b]633;C\x07\x1b]633;D;7\x07\x1b]633;A\x07\x1b]633;A\x07")
        .unwrap();
    assert_eq!(session.last_command().unwrap().id, command.id);
    assert_eq!(session.last_command().unwrap().exit_code, Some(7));
    assert!(session.previous_command(command.id).is_none());
    let snapshot = session.intelligence();
    assert_eq!(snapshot.capabilities.osc633, CapabilityEvidence::Observed);
    assert_eq!(snapshot.capabilities.osc133, CapabilityEvidence::Unknown);
    assert_eq!(
        snapshot.shell.as_ref().unwrap().protocol,
        ShellProtocol::Osc633
    );
    assert_eq!(
        snapshot.shell.as_ref().unwrap().source,
        IntelligenceSource::VsCodeShellIntegration
    );
    let history = session.signal_transitions(0);
    let encoded = serde_json::to_string(&history).unwrap();
    assert!(!encoded.contains("private-token") && !encoded.contains("private-nonce"));
    assert!(history.transitions.iter().any(|event| matches!(&event.kind,
        SignalTransitionKind::Shell(shell) if shell.phase == ShellPhase::CommandLine && shell.command_reported)));
    assert_eq!(
        history
            .transitions
            .iter()
            .filter(|event| matches!(&event.kind,
        SignalTransitionKind::Shell(shell) if shell.phase == ShellPhase::PromptStart))
            .count(),
        3
    );
    let journal = serde_json::to_string(&session.events(0).unwrap()).unwrap();
    assert!(!journal.contains("private-token") && !journal.contains("private-nonce"));
}

#[test]
fn osc633_framing_properties_and_capture_policy_are_native_bounded() {
    let mut session = replay();
    session
        .feed(b"\x1b]633;P;Cwd=/private\\x20dir\x1b")
        .unwrap();
    assert_eq!(
        session.intelligence().capabilities.osc633,
        CapabilityEvidence::Unknown
    );
    session
        .feed(b"\\\x1b]633;P;IsWindows=False\x07\x1b]633;P;HasRichCommandDetection=True\x07")
        .unwrap();
    let state = session.intelligence();
    assert_eq!(state.cwd.unwrap().text, "/private dir");
    let properties = state.shell_properties.unwrap();
    assert_eq!(properties.is_windows, Some(false));
    assert_eq!(properties.rich_command_detection, Some(true));
    let revision = state.revision;
    session.feed(b"\x1b]633;D;3\x18\x1b]633;A\x1a\x1b]633;E;broken\\xGG\x07\x1b]633;P;IsWindows=invalid\x07\x1b]633;D;bad\x07").unwrap();
    assert_eq!(session.intelligence().revision, revision);
    let oversized = format!("\x1b]633;E;{}\x07", "x".repeat(16 * 1024));
    session.feed(oversized.as_bytes()).unwrap();
    assert_eq!(session.intelligence().revision, revision);
    let mut disabled = Session::replay(SessionOptions {
        semantic_capture: crate::SemanticCapture::Disabled,
        ..SessionOptions::default()
    })
    .unwrap();
    disabled
        .feed(b"\x1b]633;A\x07\x1b]633;P;Cwd=/hidden\x07\x1b]133;C\x07")
        .unwrap();
    assert_eq!(
        disabled.intelligence().capabilities,
        SignalCapabilities::default()
    );
    assert!(disabled.signal_transitions(0).transitions.is_empty());
}

#[test]
fn osc633_full_capture_decodes_only_command_text_and_keeps_history_structured() {
    for capture in [
        crate::SemanticCapture::Metadata,
        crate::SemanticCapture::Full,
    ] {
        let mut session = Session::replay(SessionOptions {
            semantic_capture: capture,
            ..SessionOptions::default()
        })
        .unwrap();
        session.feed(b"\x1b]633;A\x07\x1b]633;B\x07").unwrap();
        session
            .feed(b"\x1b]633;E;echo\\x20secret\\x3b\\\\x41\\x0a\\xFF;nonce\\xGG\x1b")
            .unwrap();
        assert_eq!(
            session.intelligence().shell.unwrap().phase,
            ShellPhase::InputStart
        );
        session.feed(b"\\\x1b]633;C\x07\x1b]633;D;0\x07").unwrap();
        let events = session.events(0).unwrap();
        let event = events
            .events
            .iter()
            .find(|event| event.kind == "command_line")
            .unwrap();
        assert_eq!(event.data["command_reported"], true);
        if capture == crate::SemanticCapture::Full {
            assert_eq!(
                event.data["command"],
                serde_json::json!(b"echo secret;\\x41\n\xff")
            );
            assert_eq!(event.data["error"], serde_json::json!([]));
        } else {
            assert!(event.data.get("command").is_none());
        }
        let history = serde_json::to_string(&session.signal_transitions(0)).unwrap();
        let commands =
            serde_json::to_string(&session.intelligence().last_command.unwrap()).unwrap();
        for structured in [history, commands] {
            assert!(!structured.contains("\"command\":"));
            assert!(!structured.contains("secret"));
            assert!(!structured.contains("nonce"));
        }
        let revision = session.intelligence().revision;
        session.feed(b"\x1b]633;E;broken\\xGG;nonce\x07").unwrap();
        assert_eq!(session.intelligence().revision, revision);
        session.feed(b"\x1b]633;E;;nonce-only\x07").unwrap();
        assert!(!session.intelligence().shell.unwrap().command_reported);
        let events = session.events(events.next_sequence).unwrap();
        let event = events
            .events
            .iter()
            .find(|event| event.kind == "command_line")
            .unwrap();
        if capture == crate::SemanticCapture::Full {
            assert_eq!(event.data["command"], serde_json::json!([]));
        }
    }
}

#[test]
fn native_kitty_options_use_parsed_values_without_text_capture() {
    let mut session = replay();
    session
        .feed(b"\x1b]133;A;aid=shell-1;k=s;redraw=last;cl=w;special_key=1;click_events=2\x07")
        .unwrap();
    let shell = session.intelligence().shell.unwrap();
    assert_eq!(shell.protocol, ShellProtocol::Osc133);
    assert_eq!(shell.aid.as_deref(), Some("shell-1"));
    assert_eq!(shell.prompt_kind, Some(ShellPromptKind::Secondary));
    assert_eq!(shell.redraw, Some(ShellRedraw::LastLine));
    assert_eq!(shell.click_mode, Some(ShellClickMode::SmartVertical));
    assert_eq!(shell.special_key, Some(true));
    assert_eq!(shell.click_events, Some(ShellClickEvents::Relative));
    session
        .feed(b"\x1b]133;A;redraw=invalid;cl=invalid;special_key=invalid;click_events=3\x07")
        .unwrap();
    let shell = session.intelligence().shell.unwrap();
    assert_eq!(
        (
            shell.redraw,
            shell.click_mode,
            shell.special_key,
            shell.click_events
        ),
        (None, None, None, None)
    );
}

#[test]
fn transient_signals_survive_coalescing_and_reset_with_explicit_gaps() {
    let mut session = Session::replay(SessionOptions {
        event_retention: Some(0),
        ..SessionOptions::default()
    })
    .unwrap();
    session.feed(b"\x1b]7501;state=blocked:kind=permission:id=tool\x07\x1b]7501;state=working:id=tool\x07\x1b]9;4;3\x07\x1b]9;4;0\x07\x1b]3008;start=cmd;type=command\x07\x1b]3008;end=cmd;exit=success;status=0\x07\x1bc").unwrap();
    let history = session.signal_transitions(0);
    assert!(!history.gap);
    assert!(history.transitions.iter().any(|event| matches!(
        &event.kind,
        SignalTransitionKind::Program {
            state: ProgramState::Blocked,
            kind: Some(BlockedKind::Permission),
            ..
        }
    )));
    assert!(history.transitions.iter().any(|event| matches!(&event.kind,
        SignalTransitionKind::Progress(Some(progress)) if progress.state == ProgressSignalState::Indeterminate)));
    assert!(history.transitions.iter().any(|event| matches!(&event.kind,
        SignalTransitionKind::Context {contexts, ..} if contexts.iter().any(|context| context.id == "cmd"))));
    assert!(
        history
            .transitions
            .iter()
            .any(|event| matches!(event.kind, SignalTransitionKind::Reset))
    );
    let evidence = session.intelligence().capabilities;
    assert_eq!(evidence.program_status, CapabilityEvidence::Observed);
    assert_eq!(evidence.progress, CapabilityEvidence::Observed);
    assert_eq!(evidence.execution_context, CapabilityEvidence::Observed);
    assert!(
        session
            .signal_transition_matches(0, |event| matches!(
                &event.kind,
                SignalTransitionKind::Program {
                    state: ProgramState::Blocked,
                    ..
                }
            ))
            .matched
    );
    let cursor = history.next_revision;
    session.feed(&vec![7; SIGNAL_HISTORY_LIMIT + 1]).unwrap();
    let lost = session.signal_transition_matches(cursor, |_| false);
    assert!(lost.gap);
    assert_eq!(lost.oldest_revision, cursor + 2);
    assert!(
        !session
            .signal_transition_matches(lost.oldest_revision - 1, |_| false)
            .gap
    );
}

#[test]
fn accepted_clear_reports_establish_evidence_and_cwd_reports_restore_provenance() {
    let mut session = replay();
    session
        .feed(b"\x1b]7501;?\x07\x1b]7501;state=clear:id=bad//id\x07")
        .unwrap();
    assert_eq!(
        session.intelligence().capabilities.program_status,
        CapabilityEvidence::Unknown
    );
    session
        .feed(b"\x1b]7501;state=clear\x07\x1b]9;4;0\x07")
        .unwrap();
    let evidence = session.intelligence().capabilities;
    assert_eq!(evidence.program_status, CapabilityEvidence::Observed);
    assert_eq!(evidence.progress, CapabilityEvidence::Observed);
    session
        .feed(b"\x1b]633;P;Cwd=/first\x07\x1b]7;file:///second\x07")
        .unwrap();
    assert_eq!(
        session.intelligence().cwd.unwrap().source,
        IntelligenceSource::Cwd
    );
    let revision = session.intelligence().revision;
    session.feed(b"\x1b]633;P;Cwd=/first\x07").unwrap();
    let state = session.intelligence();
    assert!(state.revision > revision);
    assert_eq!(
        state.cwd.unwrap(),
        TextSignal {
            source: IntelligenceSource::VsCodeShellIntegration,
            text: "/first".into(),
        }
    );
}

#[test]
fn sticky_context_exit_is_not_repeated_by_unrelated_context_closes() {
    let mut session = replay();
    session.feed(b"\x1b]3008;start=shell;type=shell\x07\x1b]3008;start=cmd;type=command\x07\x1b]3008;end=cmd;status=7\x07").unwrap();
    let cursor = session.intelligence().revision;
    assert_eq!(
        session.intelligence().context_exit.unwrap().context_id,
        "cmd"
    );
    session.feed(b"\x1b]3008;end=shell\x07").unwrap();
    assert_eq!(
        session.intelligence().context_exit.unwrap().context_id,
        "cmd"
    );
    assert!(
        !session
            .signal_transition_matches(cursor, |transition| matches!(
                transition.kind,
                SignalTransitionKind::Context { exit: Some(_), .. }
            ))
            .matched
    );
    assert!(session.signal_transition_matches(cursor, |transition| matches!(
        &transition.kind, SignalTransitionKind::Context { contexts, exit: None } if contexts.is_empty()
    )).matched);
}

#[test]
fn repeated_program_and_progress_reports_remain_fresh_observations() {
    let mut session = replay();
    let reports = b"\x1b]7501;state=blocked:kind=permission:id=tool\x07\x1b]9;4;2;40\x07";
    session.feed(reports).unwrap();
    let cursor = session.intelligence().revision;
    session.feed(reports).unwrap();
    let history = session.signal_transitions(cursor);
    assert_eq!(history.transitions.len(), 2);
    assert!(
        session
            .signal_transition_matches(cursor, |transition| matches!(
                &transition.kind, SignalTransitionKind::Program {
                    id, state: ProgramState::Blocked, kind: Some(BlockedKind::Permission), ..
                } if id == "tool"
            ))
            .matched
    );
    assert!(
        session
            .signal_transition_matches(cursor, |transition| matches!(
                &transition.kind, SignalTransitionKind::Progress(Some(signal))
                    if signal.state == ProgressSignalState::Error && signal.progress == Some(40)
            ))
            .matched
    );
    assert_eq!(session.intelligence().programs.len(), 1);
    session
        .feed(b"\x1b]7501;state=clear:id=tool\x07\x1b]9;4;0\x07")
        .unwrap();
    let cursor = session.intelligence().revision;
    session
        .feed(b"\x1b]7501;state=clear:id=tool\x07\x1b]9;4;0\x07")
        .unwrap();
    assert!(
        session
            .signal_transition_matches(cursor, |transition| matches!(
                &transition.kind, SignalTransitionKind::ClearProgram { id } if id == "tool"
            ))
            .matched
    );
    assert!(
        session
            .signal_transition_matches(cursor, |transition| matches!(
                transition.kind,
                SignalTransitionKind::Progress(None)
            ))
            .matched
    );
}
