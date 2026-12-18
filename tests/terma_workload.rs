#![cfg(all(unix, feature = "shared-io"))]

use std::{
    process::Command,
    time::{Duration, Instant},
};
use terminal_engine::{
    Scheduler, Session, SessionId, SessionOptions,
    transport::{Backend, with_backend},
};

// Terma's isolated driver journey types text, presses Enter, waits for visible
// results, and resizes: ../terma/packages/test/src/index.test.ts:159-182.
// Its public testing example checks a computed result, not echoed input:
// ../terma/skills/terma/references/testing.md:18-32.
#[test]
fn automation_waits_for_results_and_retains_the_final_screen() {
    for backend in [Backend::Dedicated, Backend::Sharded] {
        with_backend(backend, || run_journey(backend));
    }
}

fn run_journey(backend: Backend) {
    let mut scheduler = Scheduler::default();
    let mut command = Command::new("/bin/sh");
    command.args([
        "-c",
        r#"
        stty -echo || exit 10
        printf '\033[?25lValue: '
        IFS= read -r value || exit 11
        [ "$value" = 41 ] || exit 12
        printf '\r\033[2K\033[32mUpdated value: %s\033[0m\r\nConfirm (yes/no): ' "$((value + 1))"
        IFS= read -r confirm || exit 13
        [ "$confirm" = yes ] || exit 14
        printf '\r\033[2KCommitted: %s; size: ' "$((value + 1))"
        stty size || exit 15
        printf '\033[?25h'
        "#,
    ]);
    // Neither shell startup files nor the current workspace are part of this journey.
    let home = tempfile::tempdir().unwrap();
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", home.path())
        .env("LC_ALL", "C")
        .current_dir(home.path());
    let id = scheduler
        .spawn_command(
            {
                let mut options: SessionOptions = SessionOptions::default();
                options.columns = 40;
                options.rows = 6;
                options.shell_integration = false;
                options
            },
            command,
        )
        .unwrap();
    // This deadline bounds the whole interaction; it does not pace or poll it.
    let deadline = Instant::now() + Duration::from_secs(3);
    wait_until(&mut scheduler, id, deadline, backend, |session| {
        session.read("screen", "plain").unwrap().contains("Value:")
    });
    scheduler
        .with_session(id, |session| {
            session.commit_text("41").unwrap();
            session.key("Enter").unwrap();
        })
        .unwrap();
    wait_until(&mut scheduler, id, deadline, backend, |session| {
        session
            .read("screen", "plain")
            .unwrap()
            .contains("Updated value: 42\nConfirm (yes/no):")
    });
    scheduler
        .with_session(id, |session| {
            session.resize(52, 8, 8, 16).unwrap();
            session.commit_text("ye").unwrap();
            session.commit_text("s").unwrap();
            session.key("Enter").unwrap();
        })
        .unwrap();
    wait_until(&mut scheduler, id, deadline, backend, |session| {
        !session.is_alive() && session.output_drained()
    });

    let session = scheduler.session(id).unwrap();
    assert_eq!(session.info().exit_code, Some(0), "{backend:?}");
    let screen = session.read("screen", "plain").unwrap();
    assert_eq!(
        screen.trim(),
        "Updated value: 42\nCommitted: 42; size: 8 52",
        "{backend:?}"
    );
    assert_eq!(session.info().columns, 52, "{backend:?}");
    assert_eq!(session.info().rows, 8, "{backend:?}");
}

fn wait_until(
    scheduler: &mut Scheduler,
    id: SessionId,
    deadline: Instant,
    backend: Backend,
    ready: impl Fn(&Session) -> bool,
) {
    loop {
        for update in scheduler.service() {
            assert!(update.error.is_none(), "{backend:?}: {:?}", update.error);
        }
        let session = scheduler.session(id).unwrap();
        if ready(session) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{backend:?}: terminal did not reach the expected state: {:?}",
            session.read("screen", "plain").unwrap()
        );
        assert!(
            scheduler.wait(Some(deadline.saturating_duration_since(Instant::now()))),
            "{backend:?}: terminal activity timed out"
        );
    }
}
