use super::*;
#[cfg(feature = "pty")]
use std::process::Command;

pub(super) enum Backend {
    #[cfg(feature = "pty")]
    Owned(pty::Pty),
    Attached(Box<dyn HostTransport>),
    Replay,
}

impl PtySize {
    pub(super) fn new(columns: u32, rows: u32, cell_width: u32, cell_height: u32) -> Result<Self> {
        validate_size(columns, rows, cell_width, cell_height)?;
        Ok(Self {
            columns: columns as u16,
            rows: rows as u16,
            width: (columns * cell_width) as u16,
            height: (rows * cell_height) as u16,
        })
    }
}

impl Session {
    #[cfg(feature = "pty")]
    /// Start an interactive shell. Integrated Bash reads login profiles via
    /// `--rcfile`; disable integration for native login-shell semantics.
    pub fn spawn(options: SessionOptions) -> Result<Self> {
        Self::spawn_with_resume(options, None)
    }

    #[cfg(feature = "pty")]
    /// Only the host can opt in to program resume reports.
    pub fn spawn_with_resume(
        options: SessionOptions,
        handler: Option<Box<dyn crate::ResumeHandler>>,
    ) -> Result<Self> {
        let shell = match &options.shell {
            Some(shell) => shell.clone(),
            None => crate::shell::default_shell()?,
        };
        pty::validate_shell(&shell)?;
        Self::start(options, handler, |options, size, token| {
            pty::Pty::spawn(
                &shell,
                options.cwd.as_deref(),
                size,
                options.shell_integration,
                token,
                &options.identity,
            )
        })
    }

    #[cfg(feature = "pty")]
    /// Start a literal command without shell quoting, login arguments or startup hooks.
    /// A working directory set on the command takes precedence over `options.cwd`.
    pub fn spawn_command(mut options: SessionOptions, mut command: Command) -> Result<Self> {
        if let Some(cwd) = command.get_current_dir() {
            options.cwd = Some(cwd.to_owned());
        } else if let Some(cwd) = &options.cwd {
            command.current_dir(cwd);
        }
        Self::start(options, None, |options, size, _| {
            pty::Pty::command(command, size, &options.identity)
        })
    }

    #[cfg(feature = "pty")]
    /// Start a reviewed, file-pinned executable as a *new* process, never from VT state.
    pub fn resume(
        mut options: SessionOptions,
        program: crate::ResumeProgram,
        handler: Option<Box<dyn crate::ResumeHandler>>,
    ) -> Result<Self> {
        options.cwd = Some(program.cwd.clone());
        Self::start(options, handler, |options, size, token| {
            pty::Pty::resume(program, size, token, &options.identity)
        })
    }

    #[cfg(feature = "pty")]
    fn start(
        options: SessionOptions,
        handler: Option<Box<dyn crate::ResumeHandler>>,
        spawn: impl FnOnce(&SessionOptions, PtySize, Option<&str>) -> io::Result<pty::Pty>,
    ) -> Result<Self> {
        let (terminal, size) = Self::new_terminal(&options)?;
        let pty = spawn(&options, size, handler.as_ref().map(|h| h.token()))?;
        let cwd = options
            .cwd
            .as_deref()
            .map(|path| path.to_string_lossy().into_owned())
            .or_else(|| {
                std::env::current_dir()
                    .ok()
                    .map(|path| path.to_string_lossy().into_owned())
            });
        Self::from_terminal(
            terminal,
            Backend::Owned(pty),
            options.cell_width,
            options.cell_height,
            cwd,
            &options,
            handler,
        )
    }

    fn new_terminal(options: &SessionOptions) -> Result<(Terminal<'static, 'static>, PtySize)> {
        let size = PtySize::new(
            options.columns,
            options.rows,
            options.cell_width,
            options.cell_height,
        )?;
        #[cfg(feature = "png")]
        vt::png_setup()?;
        let mut terminal = Terminal::new(size.columns, size.rows)?;
        vt::configure(&mut terminal, options)?;
        vt::apply_theme(&mut terminal, &options.theme)?;
        terminal.resize(
            size.columns,
            size.rows,
            options.cell_width,
            options.cell_height,
        )?;
        Ok((terminal, size))
    }

    /// Attach to a running host transport. The host feeds output and reports exit
    /// after draining it. The engine never launches, signals or waits for that process.
    pub fn attach(options: SessionOptions, mut host: impl HostTransport + 'static) -> Result<Self> {
        let (terminal, size) = Self::new_terminal(&options)?;
        host.resize(size)?;
        let cwd = options
            .cwd
            .as_deref()
            .map(|path| path.to_string_lossy().into_owned());
        Self::from_terminal(
            terminal,
            Backend::Attached(Box::new(host)),
            options.cell_width,
            options.cell_height,
            cwd,
            &options,
            #[cfg(feature = "pty")]
            None,
        )
    }

    /// Send a host-generated terminal reply without treating it as user input.
    /// Only host-managed sessions accept this path; native replies stay suppressed.
    pub fn send_reply(&mut self, bytes: &[u8]) -> Result<()> {
        if self.reply_policy != crate::ReplyPolicy::HostManaged {
            return Err("host replies require the host-managed reply policy".into());
        }
        self.check_reply()?;
        self.outbound.submit(bytes)?;
        if !bytes.is_empty() {
            self.effects.borrow_mut().stream.reply(bytes);
        }
        self.check_reply()
    }

    /// Seal the host stream after its final output. The screen remains readable.
    pub fn finish_attached(&mut self, code: i32) -> Result<()> {
        self.finish_attached_with_termination(crate::termination::ProcessTermination::Exited {
            code,
        })
    }

    /// Seal the host stream with its process status after the final output.
    pub fn finish_attached_with_termination(
        &mut self,
        termination: crate::termination::ProcessTermination,
    ) -> Result<()> {
        let Outbound::Attached { exit, .. } = &*self.outbound else {
            return Err("only an attached host can report exit".into());
        };
        if exit.get().is_some() {
            return Err("host already reported exit".into());
        }
        exit.set(Some(termination));
        self.refresh()?;
        Ok(())
    }

    /// Create process-free VT state. Replay never sends input or terminal replies.
    pub fn replay(options: SessionOptions) -> Result<Self> {
        let (terminal, _) = Self::new_terminal(&options)?;
        Self::from_terminal(
            terminal,
            Backend::Replay,
            options.cell_width,
            options.cell_height,
            None,
            &options,
            #[cfg(feature = "pty")]
            None,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ReplyPolicy, SemanticCapture, TerminalIdentity};

    #[derive(Clone, Default)]
    struct Capture(Rc<RefCell<Vec<u8>>>);

    impl io::Write for Capture {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.borrow_mut().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl HostTransport for Capture {
        fn resize(&mut self, _: PtySize) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn native_queries_use_session_owned_identity_after_terminal_moves() {
        let capture = Capture::default();
        let mut session = Session::attach(
            SessionOptions {
                identity: TerminalIdentity {
                    enquiry: "custom-enquiry".into(),
                    xtversion: "custom-terminal 2.3".into(),
                    ..TerminalIdentity::default()
                },
                ..SessionOptions::default()
            },
            capture.clone(),
        )
        .unwrap();
        session.feed(b"\x05\x1b[>q").unwrap();
        assert_eq!(
            capture.0.borrow().as_slice(),
            b"custom-enquiry\x1bP>|custom-terminal 2.3\x1b\\"
        );
        session
            .terminal
            .set_enquiry_response("replacement".into())
            .unwrap();
        capture.0.borrow_mut().clear();
        session.feed(b"\x05").unwrap();
        assert_eq!(capture.0.borrow().as_slice(), b"replacement");
        assert!(session.send_reply(b"host").is_err());
    }

    #[test]
    fn reply_ownership_suppresses_native_responses_but_not_explicit_paste() {
        for reply_policy in [ReplyPolicy::HostManaged, ReplyPolicy::Disabled] {
            let capture = Capture::default();
            let options = SessionOptions {
                reply_policy,
                ..SessionOptions::default()
            };
            let mut session = Session::attach(options.clone(), capture.clone()).unwrap();
            session
                .feed(
                    b"\x05\x1b[>q\x1b[c\x1b[5n\x1b[6n\x1b[?1$p\x1b]52;c;?\x1b\\\
                  \x1b]7501;?\x1b\\\x1b[?2048h",
                )
                .unwrap();
            assert!(capture.0.borrow().is_empty());
            vt::paste(&mut session.terminal, &session.effects, |writer| {
                writer.write_all(b"explicit")
            })
            .unwrap();
            assert_eq!(capture.0.borrow().as_slice(), b"explicit");
            capture.0.borrow_mut().clear();
            if reply_policy == ReplyPolicy::HostManaged {
                session.send_reply(b"\x1b[0n").unwrap();
                assert_eq!(capture.0.borrow().as_slice(), b"\x1b[0n");
                session.finish_attached(0).unwrap();
                assert!(session.send_reply(b"late").is_err());
                assert!(
                    Session::replay(options)
                        .unwrap()
                        .send_reply(b"replay")
                        .is_err()
                );
            } else {
                assert!(session.send_reply(b"disabled").is_err());
                assert!(capture.0.borrow().is_empty());
            }
        }
    }

    #[test]
    fn semantic_capture_requires_consent_for_lossless_command_and_error_payloads() {
        for semantic_capture in [
            SemanticCapture::Disabled,
            SemanticCapture::Metadata,
            SemanticCapture::Full,
        ] {
            let mut session = Session::replay(SessionOptions {
                semantic_capture,
                ..SessionOptions::default()
            })
            .unwrap();
            session
                .feed(
                    b"\x1b]133;A\x07\x1b]133;B\x07\
                  \x1b]133;C;cmdline_url=secret%20%ff\x07\x1b]133;D;7;err=private\x07",
                )
                .unwrap();
            let batch = session.events(0).unwrap();
            let command = batch
                .events
                .iter()
                .find(|event| event.kind == "output_start");
            let error = batch
                .events
                .iter()
                .find(|event| event.kind == "command_end");
            if semantic_capture == SemanticCapture::Disabled {
                assert!(command.is_none() && error.is_none());
                assert!(session.intelligence().shell.is_none());
                continue;
            }
            let command = &command.unwrap().data;
            let error = &error.unwrap().data;
            assert_eq!(command["command_reported"], true);
            assert_eq!(error["error_reported"], true);
            assert_eq!(error["exit_code"], 7);
            if semantic_capture == SemanticCapture::Full {
                assert_eq!(command["command"], json!(b"secret \xff".as_slice()));
                assert_eq!(error["error"], json!(b"private".as_slice()));
            } else {
                assert!(command.get("command").is_none());
                assert!(error.get("error").is_none());
                assert!(!serde_json::to_string(&batch).unwrap().contains("private"));
                assert!(!serde_json::to_string(&batch).unwrap().contains("secret"));
            }
        }
    }
}
