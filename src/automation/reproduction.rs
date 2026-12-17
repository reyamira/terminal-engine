//! Explicit command capture and process-free verification.
//!
//! Only `capture` starts a process. Replay and verification never execute commands.

use super::{ExecuteOptions, ExecutionStatus, execute};
use crate::{ProcessTermination, Session, SessionOptions, recording};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path, process::Command, time::Duration};

/// Runtime input. Secret values are omitted from provenance and disable output retention.
/// This type deliberately does not implement `Debug` or serialization.
pub enum Value {
    Public(String),
    Secret(String),
}

impl Value {
    fn value(&self) -> &str {
        match self {
            Self::Public(value) | Self::Secret(value) => value,
        }
    }

    fn retained(&self) -> Option<String> {
        match self {
            Self::Public(value) => Some(value.clone()),
            Self::Secret(_) => None,
        }
    }
}

/// All command inputs are explicit. The parent environment is never inherited.
/// Program and working directory must be absolute. No shell is inserted.
pub struct Inputs {
    pub program: String,
    pub arguments: Vec<Value>,
    pub directory: String,
    pub environment: BTreeMap<String, Value>,
    /// Caller-declared source revisions, artifact digests, or other external inputs.
    /// These labels are public provenance, not automatically collected file contents.
    pub artifacts: BTreeMap<String, String>,
}

/// Output retention requires explicit consent: child output can contain secrets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputCapture {
    Omit,
    Retain { max_bytes: usize },
}

#[derive(Clone, Copy, Debug)]
pub struct Options {
    pub timeout: Duration,
    pub columns: u32,
    pub rows: u32,
    pub max_terminal_cells: usize,
    /// Bounds argument and environment/artifact entry counts, including default LANG.
    pub max_input_fields: usize,
    /// Bounds the aggregate bytes in explicit inputs, including runtime secrets.
    /// Use `max_input_fields` to bound empty values and container overhead.
    pub max_input_bytes: usize,
    pub output: OutputCapture,
    pub recording_limits: recording::RetentionLimits,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(30),
            columns: 80,
            rows: 24,
            max_terminal_cells: 1024 * 1024,
            max_input_fields: 1024,
            max_input_bytes: 64 * 1024,
            output: OutputCapture::Omit,
            recording_limits: recording::RetentionLimits {
                max_events: 4,
                max_heap_bytes: 2 * 1024 * 1024,
            },
        }
    }
}

/// Declared execution context, not proof of executable or filesystem identity.
/// `None` marks a secret argument or environment value; its value is never retained.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Provenance {
    pub engine_version: String,
    pub operating_system: String,
    pub architecture: String,
    pub program: String,
    pub arguments: Vec<Option<String>>,
    pub directory: String,
    pub environment: BTreeMap<String, Option<String>>,
    pub artifacts: BTreeMap<String, String>,
    pub columns: u32,
    pub rows: u32,
    pub timeout: Duration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Completion {
    Finished { termination: ProcessTermination },
    TimedOut,
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Incomplete {
    OutputOmitted,
    SecretInputs,
    OutputLimit,
    RecordingLimit,
    Interrupted,
}

/// A trusted native artifact. Native snapshot compatibility follows `Recording`.
/// Event times describe offline reconstruction, not original process timing.
#[derive(Debug, Serialize, Deserialize)]
pub struct Capture {
    version: u32,
    pub provenance: Provenance,
    pub completion: Completion,
    pub duration: Duration,
    pub incomplete: Vec<Incomplete>,
    recording: recording::Recording,
    final_text: String,
}

/// Diagnostics carry positions and lengths, never potentially sensitive output bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Divergence {
    Incomplete {
        expected: Vec<Incomplete>,
        actual: Vec<Incomplete>,
    },
    Provenance,
    Completion {
        expected: Completion,
        actual: Completion,
    },
    Output {
        offset: usize,
        expected_len: usize,
        actual_len: usize,
    },
    TerminalText {
        offset: usize,
        expected_len: usize,
        actual_len: usize,
    },
}

impl Capture {
    pub fn recording(&self) -> &recording::Recording {
        &self.recording
    }

    /// Consume the artifact for zero-copy, transport-free playback.
    pub fn into_playback(self) -> crate::Result<recording::Playback> {
        self.validate()?;
        recording::Playback::new(self.recording, terminal_options(&self.provenance))
    }

    /// Rebuild from the initial checkpoint and every recorded event, without sleeps.
    /// Incomplete capture can be inspected but never verifies as a complete execution.
    pub fn verify(&self) -> crate::Result<Vec<Divergence>> {
        self.validate()?;
        let mut divergences = Vec::new();
        if !self.incomplete.is_empty() {
            divergences.push(Divergence::Incomplete {
                expected: Vec::new(),
                actual: self.incomplete.clone(),
            });
        }
        let text = self.replayed_text()?;
        if let Some(offset) = difference(self.final_text.as_bytes(), text.as_bytes()) {
            divergences.push(Divergence::TerminalText {
                offset,
                expected_len: self.final_text.len(),
                actual_len: text.len(),
            });
        }
        Ok(divergences)
    }

    /// Compare two already captured executions. This never runs either command.
    /// Raw byte offsets ignore output chunk boundaries and wall-clock timing.
    pub fn verify_against(&self, expected: &Self) -> crate::Result<Vec<Divergence>> {
        let mut divergences = self.verify()?;
        expected.validate()?;
        if !expected.incomplete.is_empty() {
            divergences.push(Divergence::Incomplete {
                expected: expected.incomplete.clone(),
                actual: self.incomplete.clone(),
            });
        }
        if self.provenance != expected.provenance {
            divergences.push(Divergence::Provenance);
        }
        if self.completion != expected.completion {
            divergences.push(Divergence::Completion {
                expected: expected.completion,
                actual: self.completion,
            });
        }
        let expected_len = expected.output_bytes().count();
        let actual_len = self.output_bytes().count();
        let offset = expected
            .output_bytes()
            .zip(self.output_bytes())
            .position(|(a, b)| a != b)
            .or_else(|| (expected_len != actual_len).then_some(expected_len.min(actual_len)));
        if let Some(offset) = offset {
            divergences.push(Divergence::Output {
                offset,
                expected_len,
                actual_len,
            });
        }
        Ok(divergences)
    }

    /// Serialize only retained data. No files are created by this API.
    pub fn to_json(&self) -> crate::Result<Vec<u8>> {
        serde_json::to_vec(self).map_err(crate::Error::from)
    }

    /// Load trusted native data with a serialized byte bound before decoding.
    /// This is not an untrusted interchange or cryptographic authenticity format.
    pub fn from_json(bytes: &[u8], max_bytes: usize) -> crate::Result<Self> {
        if bytes.len() > max_bytes {
            return Err("reproduction artifact exceeds byte limit".into());
        }
        let capture: Self = serde_json::from_slice(bytes)?;
        capture.validate()?;
        Ok(capture)
    }

    fn validate(&self) -> crate::Result<()> {
        if self.version != 1 {
            return Err("unsupported reproduction version".into());
        }
        self.recording.validate()?;
        let size = self.recording.initial_size();
        if size.columns != self.provenance.columns || size.rows != self.provenance.rows {
            return Err("reproduction geometry differs from provenance".into());
        }
        Ok(())
    }

    fn replayed_text(&self) -> crate::Result<String> {
        let checkpoint = &self.recording.checkpoints()[0];
        let options = terminal_options(&self.provenance);
        let mut session = match checkpoint.continuation() {
            Some(continuation) => {
                Session::restore_with_continuation(checkpoint.snapshot(), continuation, options)?
            }
            None => Session::restore(checkpoint.snapshot(), options)?,
        };
        let mut exit_code = None;
        for event in self
            .recording
            .events()
            .iter()
            .skip(checkpoint.event_index())
        {
            recording::apply_event(&mut session, &event.kind, &mut exit_code)?;
        }
        session.view()?.read("screen", "plain")
    }

    fn output_bytes(&self) -> impl Iterator<Item = u8> + '_ {
        self.recording
            .events()
            .iter()
            .flat_map(|event| match &event.kind {
                recording::Event::Output { bytes } => bytes.as_slice(),
                _ => &[],
            })
            .copied()
    }
}

/// Execute exactly once with explicit inputs and bounded capture.
/// Secret inputs force output omission, including terminal state derived from output.
/// Child filesystem/network access is not sandboxed. No automatic retry exists.
pub fn capture(mut inputs: Inputs, options: Options) -> crate::Result<Capture> {
    if !Path::new(&inputs.program).is_absolute() || !Path::new(&inputs.directory).is_absolute() {
        return Err("reproduction requires absolute program and working directory paths".into());
    }
    if u64::from(options.columns) * u64::from(options.rows) > options.max_terminal_cells as u64 {
        return Err("reproduction terminal exceeds cell limit".into());
    }
    // These values belong to the engine's PTY identity, not caller environment.
    if [
        "TERM",
        "COLORTERM",
        "TERM_PROGRAM",
        "TERM_PROGRAM_VERSION",
        "OSC7577_TOKEN",
    ]
    .iter()
    .any(|name| inputs.environment.contains_key(*name))
    {
        return Err("reproduction environment overrides an engine-owned variable".into());
    }
    inputs
        .environment
        .entry("LANG".into())
        .or_insert_with(|| Value::Public("C.UTF-8".into()));
    let input_fields = inputs
        .arguments
        .len()
        .saturating_add(inputs.environment.len())
        .saturating_add(inputs.artifacts.len());
    if input_fields > options.max_input_fields {
        return Err("reproduction inputs exceed field limit".into());
    }
    let input_bytes = inputs
        .arguments
        .iter()
        .map(|value| value.value().len())
        .chain(
            inputs
                .environment
                .iter()
                .map(|(key, value)| key.len().saturating_add(value.value().len())),
        )
        .chain(
            inputs
                .artifacts
                .iter()
                .map(|(key, value)| key.len().saturating_add(value.len())),
        )
        .try_fold(
            inputs.program.len().saturating_add(inputs.directory.len()),
            |total, len| total.checked_add(len),
        );
    if input_bytes.is_none_or(|bytes| bytes > options.max_input_bytes) {
        return Err("reproduction inputs exceed byte limit".into());
    }
    let secret_inputs = inputs
        .arguments
        .iter()
        .chain(inputs.environment.values())
        .any(|value| matches!(value, Value::Secret(_)));
    let mut environment: BTreeMap<_, _> = inputs
        .environment
        .iter()
        .map(|(key, value)| (key.clone(), value.retained()))
        .collect();
    let identity = crate::TerminalIdentity::default();
    environment.extend([
        ("TERM".into(), Some("xterm-256color".into())),
        ("COLORTERM".into(), Some("truecolor".into())),
        ("TERM_PROGRAM".into(), Some(identity.term_program)),
        (
            "TERM_PROGRAM_VERSION".into(),
            Some(identity.term_program_version),
        ),
    ]);
    let provenance = Provenance {
        engine_version: env!("CARGO_PKG_VERSION").into(),
        operating_system: std::env::consts::OS.into(),
        architecture: std::env::consts::ARCH.into(),
        program: inputs.program.clone(),
        arguments: inputs.arguments.iter().map(Value::retained).collect(),
        directory: inputs.directory.clone(),
        environment,
        artifacts: inputs.artifacts.clone(),
        columns: options.columns,
        rows: options.rows,
        timeout: options.timeout,
    };
    // Validate terminal and recording budgets before starting the real command.
    let mut session = Session::replay(terminal_options(&provenance))?;
    session.start_recording_with_limits(
        recording::Options {
            record_input: false,
            checkpoint_interval: Duration::MAX,
        },
        options.recording_limits,
    )?;
    let mut command = Command::new(&inputs.program);
    command
        .args(inputs.arguments.iter().map(Value::value))
        .current_dir(&inputs.directory)
        .env_clear();
    command.envs(
        inputs
            .environment
            .iter()
            .map(|(key, value)| (key, value.value())),
    );
    let max_output_bytes = match options.output {
        OutputCapture::Retain { max_bytes } if !secret_inputs => max_bytes,
        _ => 0,
    };
    let output = execute(
        command,
        ExecuteOptions {
            timeout: options.timeout,
            max_output_bytes,
            columns: options.columns,
            rows: options.rows,
        },
    )
    .map_err(crate::Error::data)?;
    let completion = match output.status {
        ExecutionStatus::Finished(termination) => Completion::Finished { termination },
        ExecutionStatus::TimedOut => Completion::TimedOut,
        ExecutionStatus::Cancelled => Completion::Cancelled,
    };
    session.feed(&output.output)?;
    let final_text = session.view()?.read("screen", "plain")?;
    let recording = session
        .stop_recording()
        .ok_or("reproduction recording missing")?;
    let mut incomplete = Vec::new();
    if secret_inputs {
        incomplete.push(Incomplete::SecretInputs);
    } else if matches!(options.output, OutputCapture::Omit) {
        incomplete.push(Incomplete::OutputOmitted);
    } else if output.truncated {
        incomplete.push(Incomplete::OutputLimit);
    }
    if recording.retention_stop_reason().is_some() {
        incomplete.push(Incomplete::RecordingLimit);
    }
    if !matches!(completion, Completion::Finished { .. }) {
        incomplete.push(Incomplete::Interrupted);
    }
    Ok(Capture {
        version: 1,
        provenance,
        completion,
        duration: output.duration,
        incomplete,
        recording,
        final_text,
    })
}

fn terminal_options(provenance: &Provenance) -> SessionOptions {
    SessionOptions {
        columns: provenance.columns,
        rows: provenance.rows,
        shell_integration: false,
        image_storage_limit: 0,
        scrollback_max_bytes: Some(0),
        scrollback_max_lines: Some(0),
        event_retention: Some(0),
        semantic_capture: crate::SemanticCapture::Disabled,
        ..SessionOptions::default()
    }
}

fn difference(expected: &[u8], actual: &[u8]) -> Option<usize> {
    expected
        .iter()
        .zip(actual)
        .position(|(a, b)| a != b)
        .or_else(|| (expected.len() != actual.len()).then_some(expected.len().min(actual.len())))
}

#[cfg(all(test, unix))]
mod tests;
