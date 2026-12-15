//! Launch a literal program and inspect the final screen after exit AND EOF.
use std::{
    process::Command,
    time::{Duration, Instant},
};
use terminal_engine::{Scheduler, SessionOptions};

fn main() -> terminal_engine::Result<()> {
    let mut sessions = Scheduler::default();
    let mut command = Command::new("/bin/sh");
    command.args([
        "-c",
        "printf 'ready\\n'; read -r line; printf 'received: %s\\n' \"$line\"; exit 7",
    ]);
    let id = sessions.spawn_command(SessionOptions::default(), command)?;
    let observer = sessions.session(id).unwrap().view()?;
    sessions
        .with_session(id, |s| s.send(b"hello\r"))
        .unwrap()
        .1?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let now = Instant::now();
        if now >= deadline || !sessions.wait(Some(deadline - now)) {
            return Err("timed out waiting for exit and final output".into());
        }
        for update in sessions.service() {
            if let Some(error) = update.error {
                return Err(error);
            }
            if !update.alive && update.output_drained {
                let session = sessions.session(id).unwrap();
                let exit = session
                    .intelligence()
                    .process
                    .ok_or("missing exit observation")?;
                let screen = observer.read("screen", "plain")?;
                assert_eq!(exit.exit_code, 7);
                assert!(screen.contains("received: hello"));
                println!("{screen}\nprocess exit: {}", exit.exit_code);
                return Ok(());
            }
        }
    }
}
