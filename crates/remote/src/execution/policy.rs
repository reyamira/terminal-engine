use super::*;
use std::path::{Component, Path};

impl Policy {
    pub(super) fn validate(&mut self) -> Result<()> {
        let l = &self.limits;
        let payload_bytes = l
            .output_bytes
            .checked_mul(2)
            .and_then(|bytes| bytes.checked_add(l.artifact_bytes));
        if l.workers == 0
            || l.queue == 0
            || l.history == 0
            || !(1..=MAX_HISTORY_PAGE).contains(&l.history_page)
            || l.connections == 0
            || l.streams_per_connection == 0
            || l.principals == 0
            || !(1..=MAX_OUTPUT_BYTES).contains(&l.output_bytes)
            || l.artifact_bytes as u64 > MAX_ARTIFACT_SIZE
            || payload_bytes.is_none_or(|bytes| {
                l.history_bytes < bytes || l.history_bytes.checked_add(bytes).is_none()
            })
            || l.workers
                .checked_add(l.queue)
                .and_then(|n| n.checked_add(l.history))
                .is_none()
            || std::alloc::Layout::array::<tokio::task::JoinHandle<()>>(l.workers).is_err()
            || self.operations.len() > 128
        {
            return Err(invalid("invalid execution resource ceilings"));
        }
        self.transport.validate()?;
        let parameter_bytes: usize = self
            .operations
            .values()
            .map(|operation| {
                operation
                    .parameters
                    .iter()
                    .map(|(name, values)| {
                        name.len() + values.iter().map(String::len).sum::<usize>()
                    })
                    .sum::<usize>()
            })
            .sum();
        if parameter_bytes > 256 * 1024 {
            return Err(invalid(
                "operation parameter descriptions exceed the byte ceiling",
            ));
        }
        for (name, op) in &mut self.operations {
            if !identifier(name)
                || !op.program.is_absolute()
                || !op.directory.is_absolute()
                || op.timeout.is_zero()
                || op.timeout.as_millis() > u64::MAX as u128
                || tokio::time::Instant::now()
                    .checked_add(op.timeout)
                    .is_none()
                || op.arguments.len() > 64
                || op.parameters.len() > 32
                || op.environment.len() > 64
                || op.artifacts.len() > 8
            {
                return Err(invalid("invalid host operation"));
            }
            op.program = op.program.canonicalize()?;
            op.directory = op.directory.canonicalize()?;
            if !op.program.is_file() || !op.directory.is_dir() {
                return Err(invalid("operation program or directory has the wrong type"));
            }
            for (key, values) in &op.parameters {
                if !identifier(key)
                    || values.is_empty()
                    || values.len() > 64
                    || values.iter().any(|v| !text(v, 1024))
                {
                    return Err(invalid("invalid operation parameter allowlist"));
                }
            }
            for arg in &op.arguments {
                match arg {
                    Argument::Literal(value) if text(value, 4096) => (),
                    Argument::Parameter(key) if op.parameters.contains_key(key) => (),
                    _ => return Err(invalid("invalid operation argument template")),
                }
            }
            for (key, value) in &op.environment {
                if key.is_empty()
                    || key.contains(['=', '\0'])
                    || !text(key, 128)
                    || !text(value, 4096)
                {
                    return Err(invalid("invalid host environment entry"));
                }
            }
            for (name, path) in &op.artifacts {
                if !identifier(name) || !relative_file(path) {
                    return Err(invalid(
                        "artifact paths must contain only normal relative components",
                    ));
                }
            }
        }
        Ok(())
    }
}

impl TransportConfig {
    pub(super) fn validate(&self) -> Result<()> {
        let now = tokio::time::Instant::now();
        let wait_exchange = self.wait_timeout.checked_add(self.exchange_timeout);
        if [
            self.handshake_timeout,
            self.exchange_timeout,
            self.wait_timeout,
        ]
        .iter()
        .any(|timeout| timeout.is_zero() || now.checked_add(*timeout).is_none())
            || self.wait_timeout.as_millis() > u64::MAX as u128
            || wait_exchange.is_none_or(|timeout| now.checked_add(timeout).is_none())
        {
            return Err(invalid("invalid execution transport deadlines"));
        }
        Ok(())
    }
}

impl Operation {
    pub(super) fn validate_parameters(&self, command: &Command) -> Result<()> {
        if command.parameters.len() != self.parameters.len()
            || command.parameters.iter().any(|(key, value)| {
                !self
                    .parameters
                    .get(key)
                    .is_some_and(|allowed| allowed.contains(value))
            })
        {
            return Err(invalid("parameters do not match the host allowlist"));
        }
        Ok(())
    }

    pub(super) fn arguments<'a>(&'a self, command: &'a Command) -> impl Iterator<Item = &'a str> {
        self.arguments.iter().map(|arg| match arg {
            Argument::Literal(value) => value.as_str(),
            Argument::Parameter(key) => command.parameters[key].as_str(),
        })
    }
}

impl Grant {
    pub(super) fn valid(&self) -> bool {
        self.expires_unix_ms.is_none_or(|expiry| expiry > now_ms())
    }
}

pub(super) fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
}
fn text(value: &str, max: usize) -> bool {
    value.len() <= max && !value.contains('\0')
}
fn relative_file(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && path.as_os_str().len() <= 1024
        && path
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
}
