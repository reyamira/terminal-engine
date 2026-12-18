//! One-shot, literal commands in an owned PTY.
//!
//! ```no_run
//! use std::{process::Command, time::Duration};
//! use terminal_engine::automation::{execute, ExecuteOptions};
//!
//! let mut command = Command::new("git");
//! command.args(["status", "--short"]).current_dir("/work/project");
//! let options = ExecuteOptions::default()
//!     .with_timeout(Duration::from_secs(5))
//!     .with_output_limit(64 * 1024);
//! let output = execute(command, options)?;
//! assert!(output.success());
//! print!("{}", String::from_utf8_lossy(&output.output));
//! # Ok::<(), terminal_engine::automation::Error>(())
//! ```

use super::{Cancel, Condition, ConditionPoll, Error, Wait, driver::check_updates};
use crate::{
    ProcessTermination, Scheduler, Session, SessionOptions, resources::SessionResourceLimits,
    stream,
};
use std::{
    cell::RefCell,
    num::NonZeroUsize,
    process::Command,
    rc::Rc,
    time::{Duration, Instant},
};

/// Bounds for a one-shot command. Configure arguments, environment and cwd on `Command`.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct ExecuteOptions {
    /// Total execution and output-drain deadline, starting before spawn.
    /// Owned PTY cleanup can extend past this deadline.
    pub timeout: Duration,
    /// Retain this many bytes from the start of the merged PTY stream.
    /// Zero discards output. Excess bytes still drain to avoid blocking the child.
    pub max_output_bytes: usize,
    pub columns: u32,
    pub rows: u32,
}

impl ExecuteOptions {
    /// Set the total execution and output-drain deadline.
    /// Owned PTY cleanup can extend past this deadline.
    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Retain at most this many bytes from the merged PTY stream.
    /// Zero discards output. Excess bytes still drain without blocking the child.
    #[must_use]
    pub fn with_output_limit(mut self, bytes: usize) -> Self {
        self.max_output_bytes = bytes;
        self
    }
}

impl Default for ExecuteOptions {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(30),
            max_output_bytes: 1024 * 1024,
            columns: 80,
            rows: 24,
        }
    }
}

/// Completion of the command and its output drain, or a request to stop early.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExecutionStatus {
    /// The child ended and all PTY output was serviced.
    Finished(ProcessTermination),
    TimedOut,
    Cancelled,
}

#[derive(Debug)]
pub struct ExecutionOutput {
    pub status: ExecutionStatus,
    /// Raw, merged stdout/stderr bytes, including escapes and possible echoed data.
    /// PTY line discipline can change newlines. These bytes are untrusted data.
    pub output: Vec<u8>,
    /// Wall time from startup through synchronous owned PTY cleanup.
    pub duration: Duration,
    /// The capture limit discarded at least one serviced byte.
    /// A timeout or cancellation can leave additional output unread, independently.
    pub truncated: bool,
}

impl ExecutionOutput {
    pub fn success(&self) -> bool {
        matches!(
            self.status,
            ExecutionStatus::Finished(ProcessTermination::Exited { code: 0 })
        )
    }
}

struct Capture {
    output: Vec<u8>,
    limit: usize,
    truncated: bool,
}

impl Capture {
    fn append(&mut self, bytes: &[u8]) {
        let retained = bytes.len().min(self.limit - self.output.len());
        self.output.extend_from_slice(&bytes[..retained]);
        self.truncated |= retained != bytes.len();
    }
}

/// A running one-shot command with its own scheduler and owned PTY.
///
/// `start` launches immediately. `run` services output and waits without polling timers.
/// Obtain a cancellation handle before `run` and send it to another thread if needed.
/// Cancellation, timeout, errors and dropping this value all use owned PTY cleanup:
/// hang up the child/job, escalate when required, and join transport workers.
/// This is process-group cleanup, not containment of deliberately detached descendants.
///
/// No shell is added. Arguments remain literal unless the supplied program is a shell.
/// The engine assigns stdin/stdout/stderr to the PTY and sets its terminal environment.
/// This API does not submit interactive input; commands that wait for it need a timeout.
/// Startup and engine failures return `Error`; timeout and cancellation return partial output.
/// The deadline cannot interrupt the synchronous operating-system spawn call.
pub struct Execute {
    scheduler: Scheduler,
    wait: Wait,
    capture: Rc<RefCell<Capture>>,
    started: Instant,
}

impl Execute {
    pub fn start(command: Command, options: ExecuteOptions) -> crate::Result<Self, Error> {
        let started = Instant::now();
        let deadline = started
            .checked_add(options.timeout)
            .ok_or(Error::DeadlineOverflow)?;
        let mut session = Session::spawn_command(
            SessionOptions {
                columns: options.columns,
                rows: options.rows,
                shell_integration: false,
                image_storage_limit: 0,
                scrollback_max_bytes: Some(0),
                scrollback_max_lines: Some(0),
                event_retention: Some(0),
                semantic_capture: crate::SemanticCapture::Disabled,
                ..SessionOptions::default()
            },
            command,
        )
        .map_err(Error::Session)?;
        session
            .set_resource_limits(SessionResourceLimits {
                scrollback_bytes: Some(0),
                scrollback_lines: Some(0),
                image_bytes_per_screen: 0,
                output_buffer_bytes: NonZeroUsize::new(64 * 1024),
            })
            .map_err(Error::Session)?;
        let capture = Rc::new(RefCell::new(Capture {
            output: Vec::new(),
            limit: options.max_output_bytes,
            truncated: false,
        }));
        let sink = capture.clone();
        session
            .start_stream(
                stream::Options::default(),
                move |event: stream::Event<'_>| {
                    if let stream::Data::Output(bytes) = event.data {
                        sink.borrow_mut().append(bytes);
                    }
                    Ok(())
                },
            )
            .map_err(Error::Session)?;
        let mut scheduler = Scheduler::default();
        let id = scheduler.insert(session).map_err(Error::Session)?;
        let mut wait = Wait::new(
            &scheduler,
            id,
            Condition::Exited,
            deadline.saturating_duration_since(Instant::now()),
        )?;
        // Preserve the original absolute deadline across synchronous startup.
        wait.deadline = deadline;
        Ok(Self {
            scheduler,
            wait,
            capture,
            started,
        })
    }

    pub fn cancellation_handle(&self) -> Cancel {
        self.wait.cancellation_handle()
    }

    /// Consume the command and close its PTY before returning, including on error.
    /// `Finished` guarantees both process termination and final output drain.
    pub fn run(mut self) -> crate::Result<ExecutionOutput, Error> {
        let status = match self.drive() {
            Ok(status) => status,
            Err(Error::TimedOut) => ExecutionStatus::TimedOut,
            Err(Error::Cancelled) => ExecutionStatus::Cancelled,
            Err(error) => return Err(error),
        };
        drop(self.scheduler);
        let mut capture = self.capture.borrow_mut();
        Ok(ExecutionOutput {
            status,
            output: std::mem::take(&mut capture.output),
            duration: self.started.elapsed(),
            truncated: capture.truncated,
        })
    }

    fn drive(&mut self) -> crate::Result<ExecutionStatus, Error> {
        loop {
            self.wait.check_status(Instant::now())?;
            let updates = self.scheduler.service();
            self.wait.check_status(Instant::now())?;
            check_updates(self.wait.id, &updates)?;
            // Evaluate without allocating a terminal snapshot: capture is already raw.
            match self.wait.evaluate_at(&self.scheduler, Instant::now())? {
                ConditionPoll::Matched { .. } => {
                    let termination = self.scheduler.session(self.wait.id).unwrap().termination();
                    return Ok(ExecutionStatus::Finished(termination.unwrap()));
                }
                ConditionPoll::Pending { deadline } => {
                    self.scheduler.wait_until(Some(deadline));
                }
            }
        }
    }
}

/// Run a literal command with bounded raw PTY capture and synchronous cleanup.
/// Use `Execute::start` to obtain a cancellation handle before blocking.
pub fn execute(command: Command, options: ExecuteOptions) -> crate::Result<ExecutionOutput, Error> {
    Execute::start(command, options)?.run()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use nix::{errno::Errno, sys::signal::kill, unistd::Pid};

    fn options(limit: usize) -> ExecuteOptions {
        ExecuteOptions::default()
            .with_timeout(Duration::from_secs(2))
            .with_output_limit(limit)
    }

    fn shell(script: &str) -> Command {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]);
        command
    }

    #[test]
    fn literal_arguments_and_command_context_reach_the_child() {
        let literal = "$(printf injected); * ' \"";
        let mut command = Command::new("/usr/bin/printf");
        command.args(["%s", literal]);
        let output = execute(command, options(1024)).unwrap();
        assert!(output.success());
        assert_eq!(output.output, literal.as_bytes());
        assert!(!output.truncated);

        let directory = tempfile::tempdir().unwrap();
        let mut command = shell("printf '%s|%s' \"$PWD\" \"$EXECUTE_VALUE\"");
        command
            .current_dir(directory.path())
            .env("EXECUTE_VALUE", literal);
        let output = execute(command, options(1024)).unwrap();
        assert!(output.success());
        assert_eq!(
            output.output,
            format!(
                "{}|{literal}",
                directory.path().canonicalize().unwrap().display()
            )
            .as_bytes()
        );
    }

    #[test]
    fn real_pty_merges_raw_streams_and_preserves_nonzero_status() {
        let output = execute(
            shell("test -t 0 && test -t 1 && test -t 2 || exit 99; printf '\\377\\000'; printf 'err\\n' >&2; exit 7"),
            options(1024),
        )
        .unwrap();
        assert_eq!(output.output, b"\xff\0err\r\n");
        assert_eq!(
            output.status,
            ExecutionStatus::Finished(ProcessTermination::Exited { code: 7 })
        );
        assert!(!output.success());
        assert!(!output.truncated);
        assert!(output.duration > Duration::ZERO);
    }

    #[test]
    fn capture_limits_do_not_stop_output_drain() {
        for (bytes, limit, expected, truncated) in [
            ("", 0, "", false),
            ("abc", 0, "", true),
            ("abc", 3, "abc", false),
            ("abcd", 3, "abc", true),
        ] {
            let mut command = Command::new("/usr/bin/printf");
            command.args(["%s", bytes]);
            let output = execute(command, options(limit)).unwrap();
            assert!(output.success());
            assert_eq!(output.output, expected.as_bytes());
            assert_eq!(output.truncated, truncated);
        }
        for limit in [7, 90_000] {
            let output = execute(
                shell("i=0; while [ \"$i\" -lt 2000 ]; do printf '1234567890123456789012345678901234567890'; i=$((i+1)); done; printf final; exit 9"),
                options(limit),
            )
            .unwrap();
            assert_eq!(
                output.status,
                ExecutionStatus::Finished(ProcessTermination::Exited { code: 9 })
            );
            if limit == 7 {
                assert_eq!(output.output, b"1234567");
                assert!(output.truncated);
            } else {
                assert_eq!(output.output.len(), 80_005);
                assert!(output.output.ends_with(b"final"));
                assert!(!output.truncated);
            }
        }
    }

    fn pid(execution: &Execute) -> Pid {
        Pid::from_raw(
            execution
                .scheduler
                .session(execution.wait.id)
                .unwrap()
                .info()
                .pid
                .unwrap() as i32,
        )
    }

    #[test]
    fn timeout_cancellation_and_drop_reap_owned_children() {
        let execution = Execute::start(
            shell("IFS= read -r ignored"),
            options(16).with_timeout(Duration::from_millis(20)),
        )
        .unwrap();
        let child = pid(&execution);
        let output = execution.run().unwrap();
        assert_eq!(output.status, ExecutionStatus::TimedOut);
        assert_eq!(kill(child, None), Err(Errno::ESRCH));

        let mut execution =
            Execute::start(shell("printf ready; IFS= read -r ignored"), options(16)).unwrap();
        let child = pid(&execution);
        // Synchronize on actual child output, not a sleep or startup-time guess.
        Wait::new(
            &execution.scheduler,
            execution.wait.id,
            Condition::VisibleText("ready".into()),
            Duration::from_secs(1),
        )
        .unwrap()
        .run(&mut execution.scheduler, |_, _| Ok(()))
        .unwrap();
        let cancel = execution.cancellation_handle();
        let producer = std::thread::spawn(move || cancel.cancel());
        let output = execution.run().unwrap();
        producer.join().unwrap();
        assert_eq!(output.status, ExecutionStatus::Cancelled);
        assert_eq!(output.output, b"ready");
        assert_eq!(kill(child, None), Err(Errno::ESRCH));

        let execution = Execute::start(shell("IFS= read -r ignored"), options(16)).unwrap();
        let child = pid(&execution);
        drop(execution);
        assert_eq!(kill(child, None), Err(Errno::ESRCH));
    }

    #[test]
    fn signals_are_not_flattened_to_exit_codes() {
        let output = execute(shell("kill -TERM $$"), options(0)).unwrap();
        assert!(matches!(
            output.status,
            ExecutionStatus::Finished(ProcessTermination::Signaled { signal: 15, .. })
        ));
        assert!(!output.success());
    }
}
