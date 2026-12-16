#![cfg(all(unix, feature = "pty"))]

use std::{
    env, fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};
use terminal_engine::{CommandBoundary, Session, SessionOptions, ShellPhase, ShellProtocol};

const CHILD_SHELL: &str = "TERMINAL_ENGINE_TEST_SHELL";
const DEADLINE: Duration = Duration::from_secs(5);

#[test]
#[ignore = "requires Bash 4.4+ on PATH"]
fn bash_integration() {
    isolated_shell("bash");
}

#[test]
#[ignore = "requires Zsh on PATH"]
fn zsh_integration() {
    isolated_shell("zsh");
}

#[test]
#[ignore = "requires Fish on PATH"]
fn fish_integration() {
    isolated_shell("fish");
}

fn isolated_shell(shell: &str) {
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
        "changed",
    ] {
        fs::create_dir(root.join(name)).unwrap();
    }
    fs::set_permissions(root.join("runtime"), fs::Permissions::from_mode(0o700)).unwrap();
    install_startup(shell, &root);

    // A separate test process avoids process-wide environment changes in parallel tests.
    // Clear inherited shell hooks, exported functions, and all real user startup paths.
    let output = Command::new(env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "shell_integration_child",
            "--nocapture",
        ])
        .env_clear()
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
        .env("TE_CHANGED_DIRECTORY", root.join("changed"))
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

fn install_startup(shell: &str, root: &Path) {
    match shell {
        "bash" => {
            fs::write(
                root.join("home/.bash_profile"),
                "export TE_LOGIN_STARTUP=login\n. \"$HOME/.bashrc\"\n",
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
    let initial_directory = env::current_dir().unwrap();
    let changed_directory = PathBuf::from(env::var_os("TE_CHANGED_DIRECTORY").unwrap());
    let mut session = Session::spawn(SessionOptions {
        shell: Some(shell.into_string().unwrap()),
        cwd: Some(initial_directory.clone()),
        shell_integration: true,
        ..Default::default()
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

    session.send(b"exit 0\r").unwrap();
    wait_for(
        &mut session,
        &receiver,
        "shell exit and output drain",
        |session| session.termination().is_some() && session.output_drained(),
    );
    assert_eq!(session.info().exit_code, Some(0));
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
            Path::new(path) == expected
        })
    })
}

fn run_command(session: &mut Session, receiver: &mpsc::Receiver<()>, command: &str, status: i32) {
    let previous = session.last_command().map(|record| record.id);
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
