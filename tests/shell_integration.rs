#![cfg(all(unix, feature = "pty"))]

use std::{
    env, fs,
    os::unix::{ffi::OsStrExt, fs::PermissionsExt},
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};
use terminal_engine::{
    CapabilityEvidence, CommandBoundary, ContextExitReason, ExecutionContextKind, Session,
    SessionOptions, ShellPhase, ShellPromptKind, ShellProtocol, SignalTransitionKind,
};

const CHILD_SHELL: &str = "TERMINAL_ENGINE_TEST_SHELL";
const DEADLINE: Duration = Duration::from_secs(5);

#[test]
#[ignore = "requires Bash 4.4+ on PATH"]
fn bash_integration() {
    isolated_shell("bash", "");
    // Also exercise the engine's own OSC 3008 pair on systems with systemd hooks.
    isolated_shell("bash", "unset PROMPT_COMMAND PS0\n");
}

#[test]
#[ignore = "requires Zsh on PATH"]
fn zsh_integration() {
    isolated_shell("zsh", "");
}

#[test]
#[ignore = "requires Fish on PATH"]
fn fish_integration() {
    isolated_shell("fish", "");
}

fn isolated_shell(shell: &str, bash_setup: &str) {
    let executable = env::split_paths(&env::var_os("PATH").unwrap_or_default())
        .map(|directory| directory.join(shell))
        .find(|path| {
            path.metadata().is_ok_and(|metadata| {
                metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
            })
        })
        .unwrap_or_else(|| panic!("install {shell} and put it on PATH to run this test"));
    // Keep the basename: shell selection depends on it, including on macOS.
    let executable = if executable.is_absolute() {
        executable
    } else {
        env::current_dir().unwrap().join(executable)
    };
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    for name in [
        "home",
        "config",
        "cache",
        "data",
        "state",
        "runtime",
        "system-config",
        "system-data",
        "changed space;%",
    ] {
        fs::create_dir(root.join(name)).unwrap();
    }
    fs::set_permissions(root.join("runtime"), fs::Permissions::from_mode(0o700)).unwrap();
    install_startup(shell, &root, bash_setup);

    // A separate test process avoids process-wide environment changes in parallel tests.
    // Clear inherited shell hooks, exported functions, and all real user startup paths.
    let mut child = Command::new(env::current_exe().unwrap());
    child.env_clear();
    // Offscreen builds link the Cargo-built shared library, including in this subprocess.
    #[cfg(feature = "native-offscreen")]
    if let Some(paths) = env::var_os("LD_LIBRARY_PATH") {
        child.env("LD_LIBRARY_PATH", paths);
    }
    let output = child
        .args([
            "--ignored",
            "--exact",
            "shell_integration_child",
            "--nocapture",
        ])
        .env(CHILD_SHELL, executable)
        .env("HOME", root.join("home"))
        .env("ZDOTDIR", root.join("config/zsh"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_CACHE_HOME", root.join("cache"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_STATE_HOME", root.join("state"))
        .env("XDG_RUNTIME_DIR", root.join("runtime"))
        .env("XDG_CONFIG_DIRS", root.join("system-config"))
        .env("XDG_DATA_DIRS", root.join("system-data"))
        .env("TE_CHANGED_DIRECTORY", root.join("changed space;%"))
        .env("PATH", "/usr/local/bin:/usr/bin:/bin")
        .env("LANG", "C")
        .env("LC_ALL", "C")
        .current_dir(&root)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{shell} integration failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn install_startup(shell: &str, root: &Path, bash_setup: &str) {
    match shell {
        "bash" => {
            fs::write(
                root.join("home/.bash_profile"),
                format!("{bash_setup}export TE_LOGIN_STARTUP=login\n. \"$HOME/.bashrc\"\n"),
            )
            .unwrap();
            fs::write(
                root.join("home/.bashrc"),
                "export TE_INTERACTIVE_STARTUP=interactive\nPS1='te> '\nPROMPT_COMMAND='TE_PROMPT_HOOK=hook'\n",
            )
            .unwrap();
        }
        "zsh" => {
            let config = root.join("config/zsh");
            fs::create_dir(&config).unwrap();
            fs::write(config.join(".zprofile"), "export TE_LOGIN_STARTUP=login\n").unwrap();
            fs::write(
                config.join(".zshrc"),
                "export TE_INTERACTIVE_STARTUP=interactive\nPROMPT='te> '\nprecmd() { TE_PROMPT_HOOK=hook; }\n",
            )
            .unwrap();
        }
        "fish" => {
            let config = root.join("config/fish");
            fs::create_dir(&config).unwrap();
            fs::write(
                config.join("config.fish"),
                "set -gx TE_INTERACTIVE_STARTUP interactive\n\
                 if status is-login\n    set -gx TE_LOGIN_STARTUP login\nend\n\
                 function fish_prompt\n    set -g TE_PROMPT_HOOK hook\n    printf 'te> '\nend\n",
            )
            .unwrap();
        }
        _ => unreachable!(),
    }
}

// The parent runs this exact test with an empty environment and private startup files.
#[test]
#[ignore = "isolated shell subprocess"]
fn shell_integration_child() {
    let Some(shell) = env::var_os(CHILD_SHELL) else {
        return;
    };
    let engine_shell = matches!(
        Path::new(&shell).file_name().and_then(|name| name.to_str()),
        Some("bash" | "zsh")
    );
    let initial_directory = env::current_dir().unwrap();
    let changed_directory = PathBuf::from(env::var_os("TE_CHANGED_DIRECTORY").unwrap());
    let mut session = Session::spawn({
        let mut options: SessionOptions = Default::default();
        options.shell = Some(shell.into_string().unwrap());
        options.cwd = Some(initial_directory.clone());
        options.shell_integration = true;
        options
    })
    .unwrap();
    let (sender, receiver) = mpsc::sync_channel(1);
    session.set_waker(Arc::new(move || {
        let _ = sender.try_send(());
    }));

    wait_for(
        &mut session,
        &receiver,
        "initial prompt and cwd",
        |session| prompt_ready(session) && cwd_is(session, &initial_directory),
    );
    let state = session.intelligence();
    let context = state.active_context().expect("missing shell scope");
    assert_eq!(context.kind, Some(ExecutionContextKind::Shell));
    assert!(context.pid.is_some());
    assert_eq!(
        state.capabilities.execution_context,
        CapabilityEvidence::Observed
    );
    assert!(state.remote_context().is_none());
    run_command(
        &mut session,
        &receiver,
        "printf '\\nTE_STARTUP:%s/%s/%s:END\\n' \"$TE_LOGIN_STARTUP\" \"$TE_INTERACTIVE_STARTUP\" \"$TE_PROMPT_HOOK\"\r",
        0,
    );
    assert!(
        session
            .read("screen", "plain")
            .unwrap()
            .lines()
            .any(|line| line.trim() == "TE_STARTUP:login/interactive/hook:END"),
        "login startup, interactive startup, and the user prompt hook must all survive injection"
    );

    run_command(&mut session, &receiver, "command sh -c 'exit 23'\r", 23);
    run_command(&mut session, &receiver, "true\r", 0);
    if engine_shell {
        // An empty line redraws the prompt but must not manufacture a command.
        let previous = session.last_command().unwrap();
        let revision = session.intelligence().revision;
        session.send(b"\r").unwrap();
        wait_for(&mut session, &receiver, "empty input prompt", |session| {
            session.signal_matches(|state| state.revision > revision) && prompt_ready(session)
        });
        assert_eq!(session.last_command().unwrap().id, previous.id);

        let revision = session.intelligence().revision;
        session.send(b"printf '%s\\n' 'line one\r").unwrap();
        wait_for(&mut session, &receiver, "continuation prompt", |session| {
            session
                .signal_transitions(revision)
                .transitions
                .iter()
                .any(|transition| {
                    matches!(&transition.kind, SignalTransitionKind::Shell(shell)
                    if shell.phase == ShellPhase::PromptStart
                    && shell.prompt_kind == Some(ShellPromptKind::Continuation))
                })
        });
        assert_eq!(session.last_command().unwrap().id, previous.id);
        run_command(&mut session, &receiver, "line two'\r", 0);
    }
    run_command(
        &mut session,
        &receiver,
        "cd -- \"$TE_CHANGED_DIRECTORY\"\r",
        0,
    );
    assert!(cwd_is(&session, &changed_directory), "cwd must follow cd");
    assert!(
        session.is_alive(),
        "command completion must not end the shell"
    );

    session.send(b"exit 19\r").unwrap();
    wait_for(
        &mut session,
        &receiver,
        "shell exit and output drain",
        |session| session.termination().is_some() && session.output_drained(),
    );
    assert_eq!(session.info().exit_code, Some(19));
    if engine_shell {
        assert_eq!(
            session.last_completed_command().unwrap().exit_code,
            Some(19)
        );
        assert!(session.intelligence().contexts.is_empty());
        assert_eq!(
            session.intelligence().context_exit.unwrap().status,
            Some(19)
        );
    }
}

fn prompt_ready(session: &Session) -> bool {
    session.at_prompt().unwrap()
        && session.signal_matches(|state| {
            state.shell.as_ref().is_some_and(|shell| {
                shell.protocol == ShellProtocol::Osc133 && shell.phase == ShellPhase::InputStart
            })
        })
}

fn cwd_is(session: &Session, expected: &Path) -> bool {
    // Require an observed cwd report, not only the directory supplied to spawn.
    session.signal_matches(|state| {
        state.cwd.as_ref().is_some_and(|cwd| {
            let path = cwd
                .text
                .strip_prefix("file://")
                .and_then(|uri| uri.find('/').map(|slash| &uri[slash..]))
                .unwrap_or(&cwd.text);
            decode_uri_path(path).is_some_and(|path| path == expected.as_os_str().as_bytes())
        })
    })
}

fn decode_uri_path(path: &str) -> Option<Vec<u8>> {
    let mut decoded = Vec::with_capacity(path.len());
    let mut bytes = path.as_bytes().iter().copied();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let high = char::from(bytes.next()?).to_digit(16)?;
            let low = char::from(bytes.next()?).to_digit(16)?;
            decoded.push((high * 16 + low) as u8);
        } else {
            decoded.push(byte);
        }
    }
    Some(decoded)
}

fn run_command(session: &mut Session, receiver: &mpsc::Receiver<()>, command: &str, status: i32) {
    let previous = session.last_command().map(|record| record.id);
    let revision = session.intelligence().revision;
    session.send(command.as_bytes()).unwrap();
    wait_for(session, receiver, command.trim(), |session| {
        session.last_command().is_some_and(|record| {
            Some(record.id) != previous && record.boundary == Some(CommandBoundary::CommandEnd)
        }) && prompt_ready(session)
    });
    let record = session.last_command().unwrap();
    assert_eq!(record.protocol, ShellProtocol::Osc133);
    assert!(record.started_at.is_some(), "missing OSC 133 output start");
    assert!(record.ended_at.is_some(), "missing OSC 133 completion");
    assert_eq!(record.exit_code, Some(status), "{command:?}");
    let state = session.intelligence();
    assert_eq!(
        state.contexts.len(),
        1,
        "command scope must close at the next prompt after {command:?}: {:?}, last exit {:?}",
        state.contexts,
        state.context_exit
    );
    // A shell may immediately refresh its context after ending the command.
    // Inspect the explicit end report rather than assuming it is the last update.
    let transitions = session.signal_transitions(revision);
    let mut exits = transitions.transitions.iter().filter_map(|transition| {
        if let SignalTransitionKind::Context { exit, .. } = &transition.kind {
            exit.as_ref()
        } else {
            None
        }
    });
    let end = exits
        .next()
        .expect("command scope ended without an exit report");
    assert!(exits.next().is_none(), "duplicate command scope");
    assert!(
        end.status == Some(status as u8)
            || (status == 0
                && end.status.is_none()
                && end.reason == Some(ContextExitReason::Success)),
        "unexpected context exit {end:?} for {command:?}"
    );
    assert!(session.active_command().is_none());
    assert_eq!(session.last_completed_command(), Some(record));
    if status != 0 {
        assert_eq!(session.last_failure(), Some(record));
    }
}

fn wait_for(
    session: &mut Session,
    receiver: &mpsc::Receiver<()>,
    description: &str,
    ready: impl Fn(&Session) -> bool,
) {
    // The waker is installed before checking state. Only activity or this deadline wakes us.
    let deadline = Instant::now() + DEADLINE;
    loop {
        session.tick().unwrap();
        if ready(session) {
            return;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() || receiver.recv_timeout(remaining).is_err() {
            panic!(
                "timed out waiting for {description}; state: {:?}; screen:\n{}",
                session.activity_intelligence(),
                session.read("screen", "plain").unwrap()
            );
        }
    }
}
