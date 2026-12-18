use super::{Command, Document, Reference, Unavailable};
use serde::Serialize;
use std::ops::Range;

/// Minimal single replacement that transforms the earlier UTF-8 output into the later output.
/// Unchanged prefixes and suffixes are excluded. Ranges always fall on UTF-8 boundaries.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
#[non_exhaustive]
pub enum OutputComparison {
    Equal,
    #[non_exhaustive]
    Changed {
        before: Range<usize>,
        after: Range<usize>,
    },
    #[non_exhaustive]
    Unavailable {
        before: Option<Unavailable>,
        after: Option<Unavailable>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Comparison {
    pub before: Reference,
    pub after: Reference,
    pub boundary_changed: bool,
    pub exit_code_changed: bool,
    pub protocol_changed: bool,
    pub output: OutputComparison,
}

impl Command {
    /// Compare immutable results, including results from different sessions.
    /// Unavailable output never compares equal to empty or other unavailable output.
    pub fn compare(&self, later: &Command) -> Comparison {
        let output = match (self.output.text(), later.output.text()) {
            (Some(before), Some(after)) if before == after => OutputComparison::Equal,
            (Some(before), Some(after)) => {
                let mut prefix = before
                    .bytes()
                    .zip(after.bytes())
                    .take_while(|(a, b)| a == b)
                    .count();
                while !before.is_char_boundary(prefix) || !after.is_char_boundary(prefix) {
                    prefix -= 1;
                }
                let mut suffix = before[prefix..]
                    .bytes()
                    .rev()
                    .zip(after[prefix..].bytes().rev())
                    .take_while(|(a, b)| a == b)
                    .count();
                while !before.is_char_boundary(before.len() - suffix)
                    || !after.is_char_boundary(after.len() - suffix)
                {
                    suffix -= 1;
                }
                OutputComparison::Changed {
                    before: prefix..before.len() - suffix,
                    after: prefix..after.len() - suffix,
                }
            }
            _ => {
                let reason = |output: &super::Output| match output {
                    super::Output::Unavailable(reason) => Some(*reason),
                    _ => None,
                };
                OutputComparison::Unavailable {
                    before: reason(&self.output),
                    after: reason(&later.output),
                }
            }
        };
        Comparison {
            before: self.reference,
            after: later.reference,
            boundary_changed: self.boundary != later.boundary,
            exit_code_changed: self.exit_code != later.exit_code,
            protocol_changed: self.protocol != later.protocol,
            output,
        }
    }
}

impl Document {
    pub fn compare(&self, before: Reference, after: Reference) -> Option<Comparison> {
        Some(self.command(before)?.compare(self.command(after)?))
    }
}
