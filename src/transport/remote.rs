//! Opt-in transports through installed OpenSSH, Docker, and Podman clients.
//!
//! These adapters return ordinary engine-owned [`crate::Session`] values. Use the usual
//! session input, resize, readiness, and termination APIs. Authentication and
//! connection failures appear in terminal output and the client exit status;
//! successful spawning does not establish a connection.
//!
//! SSH uses noninteractive authentication and strict existing host-key trust.
//! It does not read SSH configuration files or accept arbitrary client options.
//! Container clients use their existing environment and runtime configuration.
//! No adapter installs software, stores credentials, or changes trust settings.
//!
//! Dropping or terminating a session stops its local client. Remote processes
//! can outlive that client; these adapters do not promise remote process cleanup.
//! A remote shell must support POSIX quoting for SSH command execution.

use crate::{Error, Result};

mod container;
mod ssh;
#[cfg(test)]
mod tests;

pub use container::{Container, ContainerRuntime};
pub use ssh::Ssh;

fn validate_text(value: &str, name: &str) -> Result<()> {
    if value.is_empty() || value.chars().any(char::is_control) {
        return Err(Error::invalid(format!(
            "{name} must be nonempty and contain no control characters"
        )));
    }
    Ok(())
}

fn validate_argv(argv: &[String]) -> Result<()> {
    if argv.first().is_none_or(String::is_empty) {
        return Err(Error::invalid("a remote executable is required"));
    }
    if argv.iter().any(|value| value.contains('\0')) {
        return Err(Error::invalid("remote arguments must not contain NUL"));
    }
    Ok(())
}
