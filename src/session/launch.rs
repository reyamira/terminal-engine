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
    /// Start a login shell with optional shell integration.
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
            None => crate::shell::default_shell().map_err(|e| e.to_string())?,
        };
        pty::validate_shell(&shell)?;
        Self::start(options, handler, |options, size, token| {
            pty::Pty::spawn(
                &shell,
                options.cwd.as_deref(),
                size,
                options.shell_integration,
                token,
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
        Self::start(options, None, |_, size, _| pty::Pty::command(command, size))
    }

    #[cfg(feature = "pty")]
    /// Start a reviewed, file-pinned executable as a *new* process, never from VT state.
    pub fn resume(
        mut options: SessionOptions,
        program: crate::ResumeProgram,
        handler: Option<Box<dyn crate::ResumeHandler>>,
    ) -> Result<Self> {
        options.cwd = Some(program.cwd.clone());
        Self::start(options, handler, |_, size, token| {
            pty::Pty::resume(program, size, token)
        })
    }

    #[cfg(feature = "pty")]
    fn start(
        options: SessionOptions,
        handler: Option<Box<dyn crate::ResumeHandler>>,
        spawn: impl FnOnce(&SessionOptions, PtySize, Option<&str>) -> io::Result<pty::Pty>,
    ) -> Result<Self> {
        let (terminal, size) = Self::new_terminal(&options)?;
        let pty = spawn(&options, size, handler.as_ref().map(|h| h.token()))
            .map_err(|e| e.to_string())?;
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
        let mut terminal = Terminal::new(size.columns, size.rows).map_err(|e| e.to_string())?;
        vt::configure(&mut terminal, options)?;
        vt::apply_theme(&mut terminal, &options.theme)?;
        terminal
            .resize(
                size.columns,
                size.rows,
                options.cell_width,
                options.cell_height,
            )
            .map_err(|e| e.to_string())?;
        Ok((terminal, size))
    }

    /// Attach to a running host transport. The host feeds output and reports exit
    /// after draining it. The engine never launches, signals or waits for that process.
    pub fn attach(options: SessionOptions, mut host: impl HostTransport + 'static) -> Result<Self> {
        let (terminal, size) = Self::new_terminal(&options)?;
        host.resize(size).map_err(|e| e.to_string())?;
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

    /// Seal the host stream after its final output. The screen remains readable.
    pub fn finish_attached(&mut self, code: i32) -> Result<()> {
        let Outbound::Attached { exit, .. } = &*self.outbound else {
            return Err("only an attached host can report exit".into());
        };
        if exit.get().is_some() {
            return Err("host already reported exit".into());
        }
        exit.set(Some(code));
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
