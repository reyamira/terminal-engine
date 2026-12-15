use super::{validate_argv, validate_text};
use crate::{Error, Result, Session, SessionOptions};
use std::{path::PathBuf, process::Command};

/// An interactive PTY connection through the installed `ssh` client.
///
/// Host keys must already be trusted. Authentication uses available keys or an
/// agent, never password or confirmation prompts. SSH config files are ignored;
/// jump hosts, forwarding, and arbitrary client options are not supported.
///
/// ```no_run
/// use terminal_engine::{SessionOptions, remote::Ssh};
/// let mut target = Ssh::new("build.example.test");
/// target.user = Some("builder".into());
/// let session = target.spawn(SessionOptions::default())?;
/// # Ok::<(), terminal_engine::Error>(())
/// ```
#[derive(Clone, Debug)]
pub struct Ssh {
    /// A hostname, IPv4 address, or unbracketed IPv6 address, without a user or URL.
    pub host: String,
    pub user: Option<String>,
    pub port: u16,
    /// An absolute identity-file path. Encrypted keys require an existing agent.
    pub identity_file: Option<PathBuf>,
    /// An absolute existing known-hosts file. Defaults to OpenSSH's trust files.
    pub known_hosts_file: Option<PathBuf>,
    /// Literal executable and arguments. Empty starts the remote login shell.
    /// Command execution requires a POSIX-compatible remote login shell.
    pub argv: Vec<String>,
}

impl Ssh {
    pub fn new(host: impl Into<String>) -> Self {
        Self {
            host: host.into(),
            user: None,
            port: 22,
            identity_file: None,
            known_hosts_file: None,
            argv: Vec::new(),
        }
    }

    /// Build a literal local command; never launch a local shell.
    pub fn command(&self) -> Result<Command> {
        validate_text(&self.host, "SSH host")?;
        if self.host.starts_with('-')
            || !self.host.bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_' | b':' | b'%')
            })
        {
            return Err(Error::invalid(
                "SSH host must be a hostname or address, not a user, URL, or option",
            ));
        }
        if self.port == 0 {
            return Err(Error::invalid("SSH port must be nonzero"));
        }
        if let Some(user) = &self.user {
            validate_text(user, "SSH user")?;
            if user.starts_with('-')
                || !user
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
            {
                return Err(Error::invalid("SSH user contains unsupported characters"));
            }
        }
        let mut command = Command::new("ssh");
        command.args([
            "-F",
            "/dev/null",
            "-tt",
            "-o",
            "BatchMode=yes",
            "-o",
            "StrictHostKeyChecking=yes",
            "-o",
            "UpdateHostKeys=no",
            "-o",
            "PasswordAuthentication=no",
            "-o",
            "KbdInteractiveAuthentication=no",
            "-o",
            "ForwardAgent=no",
            "-o",
            "ClearAllForwardings=yes",
            "-o",
            "PermitLocalCommand=no",
            "-o",
            "EscapeChar=none",
            "-o",
            "ConnectTimeout=10",
            "-o",
            "ConnectionAttempts=1",
        ]);
        command.env("SSH_ASKPASS_REQUIRE", "never");
        command.arg("-p").arg(self.port.to_string());
        if let Some(user) = &self.user {
            command.arg("-l").arg(user);
        }
        if let Some(path) = &self.identity_file {
            literal_path(path, "SSH identity file")?;
            command
                .arg("-i")
                .arg(path)
                .args(["-o", "IdentitiesOnly=yes"]);
        }
        if let Some(path) = &self.known_hosts_file {
            let path = literal_path(path, "SSH known-hosts file")?;
            // OpenSSH parses -o values as config text, including quotes and escapes.
            let quoted = path.replace('\\', "\\\\").replace('"', "\\\"");
            command
                .arg("-o")
                .arg(format!("UserKnownHostsFile=\"{quoted}\""));
            command.args(["-o", "GlobalKnownHostsFile=/dev/null"]);
        }
        command.arg("--").arg(&self.host);
        if !self.argv.is_empty() {
            validate_argv(&self.argv)?;
            if self.argv[0].starts_with('-') {
                return Err(Error::invalid("SSH executable must not start with '-'"));
            }
            // SSH joins command arguments before a remote shell parses them.
            // Send one quoted command so shell syntax in any argument stays data.
            let mut remote = String::from("exec ");
            for (index, arg) in self.argv.iter().enumerate() {
                if index != 0 {
                    remote.push(' ');
                }
                remote.push('\'');
                for part in arg.split_inclusive('\'') {
                    if let Some(part) = part.strip_suffix('\'') {
                        remote.push_str(part);
                        remote.push_str("'\\''");
                    } else {
                        remote.push_str(part);
                    }
                }
                remote.push('\'');
            }
            command.arg(remote);
        }
        Ok(command)
    }

    /// Start the SSH client on the engine's owned PTY.
    pub fn spawn(&self, options: SessionOptions) -> Result<Session> {
        Session::spawn_command(options, self.command()?)
    }
}

fn literal_path<'a>(path: &'a std::path::Path, name: &str) -> Result<&'a str> {
    let value = path
        .to_str()
        .ok_or_else(|| Error::invalid(format!("{name} must be UTF-8")))?;
    validate_text(value, name)?;
    // OpenSSH expands these tokens even when a path is passed as one argv value.
    if !path.is_absolute() || value.contains(['%', '$']) {
        return Err(Error::invalid(format!(
            "{name} must be absolute and contain no '%' or '$' expansions"
        )));
    }
    Ok(value)
}

#[cfg(test)]
mod tests;
