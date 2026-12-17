use super::*;
use std::path::{Component, Path};

pub(super) const MAX_PRINCIPALS: usize = 256;
pub(super) const MAX_WAIT: Duration = Duration::from_secs(30);

impl Policy {
    pub(super) fn validate(&mut self) -> Result<()> {
        let l = &self.limits;
        if !(1..=32).contains(&l.workers)
            || !(1..=1024).contains(&l.queue)
            || !(1..=1024).contains(&l.history)
            || !(1..=64).contains(&l.connections)
            || !(1..=32).contains(&l.streams_per_connection)
            || !(1..=1024 * 1024).contains(&l.output_bytes)
            || l.artifact_bytes as u64 > MAX_ARTIFACT_SIZE
            || l.history_bytes < 2 * l.output_bytes + l.artifact_bytes
            || l.history_bytes > 256 * 1024 * 1024
            || self.operations.len() > 128
        {
            return Err(invalid("invalid execution resource ceilings"));
        }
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
                || op.timeout > Duration::from_secs(3600)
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
