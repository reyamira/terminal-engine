//! Passive recognition of terminal references. Nothing here opens links or files.

mod context;
use context::MAX_TEXT_BYTES;
pub(crate) use context::line_context;
mod text;
pub use text::recognize_text;

use crate::{Frame, Result, Session, View};
use serde::{Deserialize, Serialize};
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RecognitionKind {
    NativeLink,
    Url,
    FilePath,
    CompilerDiagnostic,
    StackTrace,
    GitCommit,
    IpAddress,
}

/// A lexical reference, not a trusted instruction or an existence check.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Recognition {
    pub kind: RecognitionKind,
    /// Half-open UTF-8 byte range in the input, or the detected logical line.
    pub range: Range<usize>,
    /// URI, unresolved filesystem path, commit hash, or IP address.
    pub target: String,
    /// One-based file line and column, when present.
    pub line: Option<u32>,
    pub column: Option<u32>,
    pub port: Option<u16>,
}

impl Recognition {
    fn new(kind: RecognitionKind, range: Range<usize>, target: impl Into<String>) -> Self {
        Self {
            kind,
            range,
            target: target.into(),
            line: None,
            column: None,
            port: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RecognitionSpan {
    /// Zero-based viewport row and column. The end column is exclusive.
    pub row: u32,
    pub column: u32,
    pub end_column: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct DetectedContent {
    pub recognition: Recognition,
    /// Displayed text, which can differ from a native link's URI.
    pub text: String,
    /// One span for each occupied viewport row, including wide-cell tails.
    pub spans: Vec<RecognitionSpan>,
}

impl Session {
    /// Detect a reference at a zero-based viewport cell without external actions.
    /// Native OSC 8 links take priority. Soft-wrapped rows form one logical line.
    /// Plain recognition includes offscreen continuations, up to 256 rows,
    /// 64 KiB of text, and 65,536 visible cells. Larger lines return an error.
    pub fn detect_at(&mut self, column: u32, row: u32) -> Result<Option<DetectedContent>> {
        let line = LogicalLine::at(self.frame()?, column, row)?;
        detect(
            line,
            column,
            row,
            |column, row| self.hyperlink(column, row),
            |first, last| self.recognition_context(first, last),
        )
    }
}

impl View {
    /// Detect in this observer's viewport without changing the source session.
    pub fn detect_at(&mut self, column: u32, row: u32) -> Result<Option<DetectedContent>> {
        let line = LogicalLine::at(self.frame()?, column, row)?;
        detect(
            line,
            column,
            row,
            |column, row| self.hyperlink(column, row),
            |first, last| self.recognition_context(first, last),
        )
    }
}

struct MappedCell {
    bytes: Range<usize>,
    span: RecognitionSpan,
}

struct LogicalLine {
    text: String,
    cells: Vec<MappedCell>,
    first: u32,
    last: u32,
}

impl LogicalLine {
    fn at(frame: &Frame, column: u32, row: u32) -> Result<Self> {
        if column >= frame.columns || row >= frame.rows {
            return Err(crate::Error::invalid("cell lies outside the viewport"));
        }
        let mut first = row as usize;
        while first > 0 && frame.lines[first - 1].wrapped {
            first -= 1;
        }
        let mut last = row as usize;
        while last + 1 < frame.lines.len() && frame.lines[last].wrapped {
            last += 1;
        }
        if (last - first + 1) * frame.columns as usize > MAX_TEXT_BYTES {
            return Err(crate::Error::new(
                crate::ErrorKind::LimitExceeded,
                "logical line exceeds recognition cell limit",
            ));
        }
        let mut text = String::new();
        let mut cells = Vec::new();
        for index in first..=last {
            let line = &frame.lines[index];
            for (column, cell) in line.cells.iter().enumerate() {
                if cell.width == 0 {
                    continue;
                }
                let start = text.len();
                if cell.text.len() > MAX_TEXT_BYTES - text.len() {
                    return Err(crate::Error::new(
                        crate::ErrorKind::LimitExceeded,
                        "logical line exceeds recognition byte limit",
                    ));
                }
                text.push_str(&cell.text);
                cells.push(MappedCell {
                    bytes: start..text.len(),
                    span: RecognitionSpan {
                        row: index as u32,
                        column: column as u32,
                        end_column: (column as u32 + u32::from(cell.width)).min(frame.columns),
                    },
                });
            }
        }
        Ok(Self {
            text,
            cells,
            first: first as u32,
            last: last as u32,
        })
    }

    fn extend(&mut self, mut prefix: String, suffix: String) -> Result<()> {
        if prefix.len() + self.text.len() + suffix.len() > MAX_TEXT_BYTES {
            return Err(crate::Error::new(
                crate::ErrorKind::LimitExceeded,
                "logical line exceeds recognition byte limit",
            ));
        }
        if !prefix.is_empty() {
            for cell in &mut self.cells {
                cell.bytes.start += prefix.len();
                cell.bytes.end += prefix.len();
            }
            prefix.push_str(&self.text);
            self.text = prefix;
        }
        self.text.push_str(&suffix);
        Ok(())
    }

    fn detected(&self, recognition: Recognition) -> DetectedContent {
        let mut spans: Vec<RecognitionSpan> = Vec::new();
        for cell in &self.cells {
            if cell.bytes.start >= recognition.range.end {
                break;
            }
            if cell.bytes.end <= recognition.range.start {
                continue;
            }
            if let Some(last) = spans.last_mut().filter(|last| last.row == cell.span.row) {
                last.end_column = cell.span.end_column;
            } else {
                spans.push(cell.span);
            }
        }
        let text = self.text[recognition.range.clone()].to_owned();
        DetectedContent {
            recognition,
            text,
            spans,
        }
    }
}

fn detect(
    mut line: LogicalLine,
    column: u32,
    row: u32,
    mut hyperlink: impl FnMut(u32, u32) -> Result<Option<String>>,
    context: impl FnOnce(u32, u32) -> Result<(String, String)>,
) -> Result<Option<DetectedContent>> {
    let Some(index) = line.cells.iter().position(|cell| {
        cell.span.row == row && (cell.span.column..cell.span.end_column).contains(&column)
    }) else {
        return Ok(None);
    };
    // Query the grapheme's head, even when the caller points at its wide tail.
    let clicked = &line.cells[index];
    if let Some(uri) = hyperlink(clicked.span.column, row)? {
        let mut first = index;
        let mut last = index;
        while first > 0 {
            let cell = &line.cells[first - 1];
            if hyperlink(cell.span.column, cell.span.row)?.as_deref() != Some(uri.as_str()) {
                break;
            }
            first -= 1;
        }
        while last + 1 < line.cells.len() {
            let cell = &line.cells[last + 1];
            if hyperlink(cell.span.column, cell.span.row)?.as_deref() != Some(uri.as_str()) {
                break;
            }
            last += 1;
        }
        return Ok(Some(line.detected(Recognition::new(
            RecognitionKind::NativeLink,
            line.cells[first].bytes.start..line.cells[last].bytes.end,
            uri,
        ))));
    }
    let (prefix, suffix) = context(line.first, line.last)?;
    line.extend(prefix, suffix)?;
    let clicked = &line.cells[index];
    Ok(recognize_text(&line.text)
        .into_iter()
        .find(|found| {
            found.range.start < clicked.bytes.end && clicked.bytes.start < found.range.end
        })
        .map(|found| line.detected(found)))
}

#[cfg(test)]
mod tests;
