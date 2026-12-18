use super::{Boundary, Command, Output, Reference, Unavailable};
use crate::{Result, ShellProtocol};
use serde::{Deserialize, Serialize};
use std::{ops::Range, time::Duration};

/// An identity remains useful when its command has not completed or was evicted.
/// IDs belong to the document namespace, not to a process or another session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandKey {
    pub document: uuid::Uuid,
    pub command_id: u64,
}

/// Evidence from explicit shell boundaries. Timing is local observation time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ExecutionMetadata {
    pub parent_id: Option<u64>,
    pub prompt_id: Option<u64>,
    pub duration: Option<Duration>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Outcome {
    Success,
    Failure,
    Unknown,
}

impl Outcome {
    pub(super) fn from_status(boundary: Boundary, exit_code: Option<i32>) -> Self {
        match (boundary, exit_code) {
            (Boundary::Completed, Some(0)) => Self::Success,
            (Boundary::Completed, Some(_)) => Self::Failure,
            _ => Self::Unknown,
        }
    }
}

/// Capture diagnostics describe evidence gaps, not parsed error messages.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Diagnostics {
    pub incomplete: bool,
    pub exit_status_unknown: bool,
    pub output_unavailable: Option<Unavailable>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ExecutionResult {
    pub outcome: Outcome,
    pub boundary: Boundary,
    pub exit_code: Option<i32>,
    /// None for archive records written before execution metadata was captured.
    pub metadata: Option<ExecutionMetadata>,
    pub diagnostics: Diagnostics,
}

impl ExecutionResult {
    pub(super) fn new(
        boundary: Boundary,
        exit_code: Option<i32>,
        metadata: Option<ExecutionMetadata>,
        output: &Output,
    ) -> Self {
        // Inferred closure never turns a process exit into a shell exit status.
        let exit_code = (boundary == Boundary::Completed)
            .then_some(exit_code)
            .flatten();
        Self {
            outcome: Outcome::from_status(boundary, exit_code),
            boundary,
            exit_code,
            metadata,
            diagnostics: Diagnostics {
                incomplete: boundary != Boundary::Completed,
                exit_status_unknown: exit_code.is_none(),
                output_unavailable: match output {
                    Output::Available(_) => None,
                    Output::Unavailable(reason) => Some(*reason),
                },
            },
        }
    }
}

/// A borrowed UTF-8 byte window. `next` is an exclusive continuation offset.
#[derive(Debug, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
#[non_exhaustive]
pub enum OutputWindow<'a> {
    #[non_exhaustive]
    Available {
        text: &'a str,
        range: Range<usize>,
        total_bytes: usize,
        next: Option<usize>,
    },
    #[non_exhaustive]
    Unavailable { reason: Unavailable },
}

impl Output {
    /// Bound output without copying it. Invalid UTF-8 offsets are rejected.
    /// A budget too small for the next code point is rejected, not rounded upward.
    pub fn window(&self, start: usize, max_bytes: usize) -> Result<OutputWindow<'_>> {
        let text = match self {
            Self::Available(text) => text,
            Self::Unavailable(reason) => return Ok(OutputWindow::Unavailable { reason: *reason }),
        };
        if !text.is_char_boundary(start) {
            return Err("output offset is not a UTF-8 boundary".into());
        }
        let mut end = start.saturating_add(max_bytes).min(text.len());
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        if end == start && start < text.len() {
            return Err("output byte budget cannot fit the next UTF-8 code point".into());
        }
        Ok(OutputWindow::Available {
            text: &text[start..end],
            range: start..end,
            total_bytes: text.len(),
            next: (end < text.len()).then_some(end),
        })
    }
}

/// Bounded machine-readable evidence; no native snapshot or hidden full output.
#[derive(Debug, Serialize)]
#[non_exhaustive]
pub struct CommandResult<'a> {
    pub reference: Reference,
    pub command_id: u64,
    pub protocol: ShellProtocol,
    pub result: ExecutionResult,
    pub output: OutputWindow<'a>,
}

impl Command {
    pub fn key(&self) -> CommandKey {
        CommandKey {
            document: self.reference.document,
            command_id: self.command_id,
        }
    }

    /// An explicit parent key, even if the parent remains active or was evicted.
    pub fn parent(&self) -> Option<CommandKey> {
        self.execution.parent_id.map(|command_id| CommandKey {
            document: self.reference.document,
            command_id,
        })
    }

    pub fn result(&self) -> ExecutionResult {
        ExecutionResult::new(
            self.boundary,
            self.exit_code,
            Some(self.execution),
            &self.output,
        )
    }

    pub fn bounded_result(&self, start: usize, max_bytes: usize) -> Result<CommandResult<'_>> {
        Ok(CommandResult {
            reference: self.reference,
            command_id: self.command_id,
            protocol: self.protocol,
            result: self.result(),
            output: self.output.window(start, max_bytes)?,
        })
    }
}
