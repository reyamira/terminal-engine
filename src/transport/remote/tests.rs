use crate::{ProcessTermination, Session};
use std::{
    sync::{Arc, mpsc},
    time::Duration,
};
use web_time::Instant;

pub(super) fn interaction_argv() -> Vec<String> {
    [
        "/bin/sh",
        "-c",
        "stty -echo; printf 'READY\\n'; IFS= read -r value; printf 'VALUE=<%s>\\n' \"$value\"; trap 'printf \"RESIZED:\"; stty size; exit 23' WINCH; printf 'RESIZE-READY\\n'; while IFS= read -r next; do :; done; exit 99",
    ].map(str::to_owned).into()
}

fn wait_until(session: &mut Session, ready: impl Fn(&Session) -> bool) {
    let (sender, receiver) = mpsc::channel();
    session.set_waker(Arc::new(move || {
        let _ = sender.send(());
    }));
    // One deadline bounds the interaction. Readiness, not a timer, drives work.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        session.tick().unwrap();
        if ready(session) {
            return;
        }
        assert!(
            session.is_alive() || !session.output_drained(),
            "remote client exited before the expected output: {:?}",
            session.screen_text()
        );
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .unwrap_or_else(|| panic!("remote interaction timed out: {:?}", session.screen_text()));
        receiver.recv_timeout(remaining).unwrap_or_else(|error| {
            panic!(
                "remote interaction failed: {error}: {:?}",
                session.screen_text()
            )
        });
    }
}

pub(super) fn wait_for_exit(session: &mut Session) {
    wait_until(session, |session| {
        !session.is_alive() && session.output_drained()
    });
}

pub(super) fn exercise(mut session: Session) {
    wait_until(&mut session, |session| {
        session.screen_text().unwrap().contains("READY")
    });
    session.send(b"~. ' $(printf not-expanded); &\n").unwrap();
    wait_until(&mut session, |session| {
        session.screen_text().unwrap().contains("RESIZE-READY")
    });
    session.resize(91, 31, 10, 20).unwrap();
    // Wake shells that defer a trapped signal while a read is blocked.
    session.send(b"go\n").unwrap();
    wait_for_exit(&mut session);
    let screen = session.screen_text().unwrap();
    assert!(
        screen.contains("VALUE=<~. ' $(printf not-expanded); &>"),
        "{screen}"
    );
    assert!(screen.contains("RESIZED:31 91"), "{screen}");
    assert_eq!(
        session.termination(),
        Some(ProcessTermination::Exited { code: 23 })
    );
}
