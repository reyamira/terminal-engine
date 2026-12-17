use super::*;

fn inputs(directory: &Path, script: &str) -> Inputs {
    Inputs {
        program: "/bin/sh".into(),
        arguments: vec![Value::Public("-c".into()), Value::Public(script.into())],
        directory: directory.to_str().unwrap().into(),
        environment: BTreeMap::new(),
        artifacts: BTreeMap::from([("source_revision".into(), "fixture-v1".into())]),
    }
}

fn retained() -> Options {
    Options {
        timeout: Duration::from_secs(2),
        output: OutputCapture::Retain { max_bytes: 4096 },
        ..Options::default()
    }
}

#[test]
fn real_command_roundtrip_and_replay_never_execute_again() {
    let directory = tempfile::tempdir().unwrap();
    let script = r#"printf called >> calls; printf '\033[31mhello\033[0m\n'; test -z "${HOME+x}""#;
    let first = capture(inputs(directory.path(), script), retained()).unwrap();
    let second = capture(inputs(directory.path(), script), retained()).unwrap();
    assert_eq!(
        first.completion,
        Completion::Finished {
            termination: ProcessTermination::Exited { code: 0 }
        }
    );
    assert!(second.verify_against(&first).unwrap().is_empty());
    assert_eq!(first.provenance.environment["LANG"], Some("C.UTF-8".into()));
    let bytes = first.to_json().unwrap();
    assert!(Capture::from_json(&bytes, bytes.len() - 1).is_err());
    let restored = Capture::from_json(&bytes, bytes.len()).unwrap();
    assert!(restored.verify().unwrap().is_empty());
    let mut playback = restored.into_playback().unwrap();
    playback.seek(playback.duration()).unwrap();
    assert!(
        playback
            .session()
            .view()
            .unwrap()
            .read("screen", "plain")
            .unwrap()
            .contains("hello")
    );
    assert_eq!(
        std::fs::read(directory.path().join("calls")).unwrap(),
        b"calledcalled"
    );
}

#[test]
fn changed_external_output_has_exact_byte_diagnostics() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("data");
    std::fs::write(&path, b"alpha").unwrap();
    let first = capture(inputs(directory.path(), "/bin/cat data"), retained()).unwrap();
    std::fs::write(&path, b"alpine").unwrap();
    let second = capture(inputs(directory.path(), "/bin/cat data"), retained()).unwrap();
    assert_eq!(
        second.verify_against(&first).unwrap(),
        vec![Divergence::Output {
            offset: 3,
            expected_len: 5,
            actual_len: 6,
        }]
    );
    let mut damaged = second;
    damaged.final_text = "not the captured terminal".into();
    assert!(matches!(
        damaged.verify().unwrap().as_slice(),
        [Divergence::TerminalText { offset: 0, .. }]
    ));
}

#[test]
fn secret_values_and_their_output_are_never_retained() {
    let directory = tempfile::tempdir().unwrap();
    let mut command = inputs(directory.path(), "printf '%s%s' \"$TOKEN\" \"$1\"");
    command.arguments.push(Value::Public("sh".into()));
    command
        .arguments
        .push(Value::Secret("argument-secret-unique".into()));
    command.environment.insert(
        "TOKEN".into(),
        Value::Secret("environment-secret-unique".into()),
    );
    let artifact = capture(command, retained()).unwrap();
    assert_eq!(artifact.incomplete, vec![Incomplete::SecretInputs]);
    assert_eq!(artifact.output_bytes().count(), 0);
    let json = String::from_utf8(artifact.to_json().unwrap()).unwrap();
    assert!(!json.contains("argument-secret-unique"));
    assert!(!json.contains("environment-secret-unique"));
    assert_eq!(artifact.provenance.arguments.last(), Some(&None));
    assert_eq!(artifact.provenance.environment["TOKEN"], None);
    assert!(matches!(
        artifact.verify().unwrap().as_slice(),
        [Divergence::Incomplete { .. }]
    ));
}

#[test]
fn bounds_and_timeouts_never_claim_complete_verification() {
    let directory = tempfile::tempdir().unwrap();
    let mut options = retained();
    options.output = OutputCapture::Retain { max_bytes: 3 };
    let artifact = capture(inputs(directory.path(), "printf 123456"), options).unwrap();
    assert_eq!(artifact.output_bytes().collect::<Vec<_>>(), b"123");
    assert_eq!(artifact.incomplete, vec![Incomplete::OutputLimit]);
    assert!(!artifact.verify().unwrap().is_empty());

    options = retained();
    options.recording_limits.max_events = 2;
    let artifact = capture(inputs(directory.path(), "printf hello"), options).unwrap();
    assert_eq!(artifact.incomplete, vec![Incomplete::RecordingLimit]);
    assert_eq!(artifact.output_bytes().count(), 0);
    assert!(!artifact.verify().unwrap().is_empty());

    options = retained();
    options.timeout = Duration::from_millis(30);
    let artifact = capture(inputs(directory.path(), "exec /bin/sleep 5"), options).unwrap();
    assert_eq!(artifact.completion, Completion::TimedOut);
    assert!(artifact.incomplete.contains(&Incomplete::Interrupted));
    assert!(!artifact.verify().unwrap().is_empty());

    options = retained();
    options.max_input_bytes = 0;
    assert!(
        capture(
            inputs(directory.path(), "printf called > forbidden"),
            options
        )
        .is_err()
    );
    options = retained();
    options.max_input_fields = 4;
    let mut command = inputs(directory.path(), "printf called > forbidden");
    command.arguments.push(Value::Public(String::new()));
    assert!(capture(command, options).is_err());
    assert!(!directory.path().join("forbidden").exists());
}

#[test]
fn explicit_locale_survives_a_parent_without_lang() {
    const CHILD: &str = "TERMINAL_ENGINE_REPRODUCTION_LOCALE_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "automation::reproduction::tests::explicit_locale_survives_a_parent_without_lang",
                "--nocapture",
            ])
            .env_remove("LANG")
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        return;
    }
    assert!(std::env::var_os("LANG").is_none());
    let directory = tempfile::tempdir().unwrap();
    let mut command = inputs(directory.path(), "printf '%s' \"$LANG\"");
    command
        .environment
        .insert("LANG".into(), Value::Public("C".into()));
    let artifact = capture(command, retained()).unwrap();
    assert_eq!(artifact.output_bytes().collect::<Vec<_>>(), b"C");
    assert_eq!(artifact.provenance.environment["LANG"], Some("C".into()));
}
