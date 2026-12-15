use super::{validate_argv, validate_text};
use crate::{Error, Result, Session, SessionOptions};
use std::process::Command;

/// An installed container client. No runtime or image is installed automatically.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContainerRuntime {
    Docker,
    Podman,
}

impl ContainerRuntime {
    fn executable(self) -> &'static str {
        match self {
            Self::Docker => "docker",
            Self::Podman => "podman",
        }
    }
}

/// Execute a literal command in an existing container with an interactive PTY.
///
/// The runtime inherits its normal environment and configuration, including its
/// endpoint. The caller must select a trusted runtime and container. This adapter
/// does not start containers, pull images, or request additional privileges.
///
/// ```no_run
/// use terminal_engine::{SessionOptions, remote::{Container, ContainerRuntime}};
/// let target = Container::new(ContainerRuntime::Docker, "development", "/bin/sh");
/// let session = target.spawn(SessionOptions::default())?;
/// # Ok::<(), terminal_engine::Error>(())
/// ```
#[derive(Clone, Debug)]
pub struct Container {
    pub runtime: ContainerRuntime,
    /// An existing container name or ID, never a runtime option.
    pub container: String,
    /// Literal executable and arguments, without shell expansion.
    pub argv: Vec<String>,
    /// A runtime user or user:group value. This never adds runtime privileges.
    pub user: Option<String>,
    /// An absolute directory inside the container, not the client's local cwd.
    pub workdir: Option<String>,
}

impl Container {
    pub fn new(
        runtime: ContainerRuntime,
        container: impl Into<String>,
        program: impl Into<String>,
    ) -> Self {
        Self {
            runtime,
            container: container.into(),
            argv: vec![program.into()],
            user: None,
            workdir: None,
        }
    }

    /// Build a literal client invocation, without a local or container shell.
    pub fn command(&self) -> Result<Command> {
        validate_text(&self.container, "container name or ID")?;
        if !self.container.as_bytes()[0].is_ascii_alphanumeric()
            || !self
                .container
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'))
        {
            return Err(Error::invalid(
                "container name or ID contains unsupported characters",
            ));
        }
        validate_argv(&self.argv)?;
        let mut command = Command::new(self.runtime.executable());
        command.args(["exec", "--interactive", "--tty"]);
        if let Some(user) = &self.user {
            validate_text(user, "container user")?;
            command.arg(format!("--user={user}"));
        }
        if let Some(workdir) = &self.workdir {
            validate_text(workdir, "container working directory")?;
            if !workdir.starts_with('/') {
                return Err(Error::invalid(
                    "container working directory must be absolute",
                ));
            }
            command.arg(format!("--workdir={workdir}"));
        }
        command.arg("--").arg(&self.container).args(&self.argv);
        Ok(command)
    }

    /// Start the runtime client on the engine's owned PTY.
    pub fn spawn(&self, options: SessionOptions) -> Result<Session> {
        Session::spawn_command(options, self.command()?)
    }
}

#[cfg(test)]
mod tests;
