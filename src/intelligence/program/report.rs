//! Produce the existing OSC 7501 protocol without terminal input or text inference.
use std::fmt::Write as _;

use base64::{Engine as _, engine::general_purpose::STANDARD};

use super::super::{BlockedKind, Event, ProgramState, text::is_display_text};
use super::{program_id, valid_name};

/// One complete application report. Missing fields replace previous values.
/// All fields remain untrusted claims; none grants permission or proves work.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct ProgramReport<'a> {
    pub id: &'a str,
    pub state: ProgramState,
    pub app: &'a str,
    pub kind: Option<BlockedKind>,
    pub progress: Option<u8>,
    pub title: &'a str,
    pub message: &'a str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ProgramReportError {
    InvalidId,
    InvalidApp,
    InvalidText,
    InvalidStateFields,
    TooLarge,
}

impl std::fmt::Display for ProgramReportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InvalidId => "program id must be a bounded slash-separated ASCII path",
            Self::InvalidApp => "application must be an ASCII name of at most 32 bytes",
            Self::InvalidText => "program text must be display-safe UTF-8",
            Self::InvalidStateFields => {
                "kind requires blocked; progress requires working or blocked and 0..=100"
            }
            Self::TooLarge => "program title exceeds 192 bytes or message exceeds 2048 bytes",
        })
    }
}

impl std::error::Error for ProgramReportError {}

impl<'a> ProgramReport<'a> {
    /// Create a complete report without optional metadata. Empty ID selects the root.
    pub const fn new(id: &'a str, state: ProgramState) -> Self {
        Self {
            id,
            state,
            app: "",
            kind: None,
            progress: None,
            title: "",
            message: "",
        }
    }

    /// Borrow a validated standalone observation without allocating or sending bytes.
    pub fn event(&self) -> Result<Event<'a>, ProgramReportError> {
        if program_id(self.id.as_bytes()).is_none() {
            return Err(ProgramReportError::InvalidId);
        }
        if !self.app.is_empty() && !valid_name(self.app.as_bytes()) {
            return Err(ProgramReportError::InvalidApp);
        }
        if (self.kind.is_some() && self.state != ProgramState::Blocked)
            || self.progress.is_some_and(|progress| {
                progress > 100
                    || !matches!(self.state, ProgramState::Working | ProgramState::Blocked)
            })
        {
            return Err(ProgramReportError::InvalidStateFields);
        }
        // These are the protocol limits, below the general display-field limit.
        // With bounded IDs and app names, the whole encoded sequence is under 4096 bytes.
        if self.title.len() > 192 || self.message.len() > 2048 {
            return Err(ProgramReportError::TooLarge);
        }
        if !is_display_text(self.title) || !is_display_text(self.message) {
            return Err(ProgramReportError::InvalidText);
        }
        Ok(Event::Program {
            id: self.id.as_bytes(),
            app: self.app.as_bytes(),
            state: self.state,
            kind: self.kind,
            progress: self.progress,
            title: self.title.as_bytes(),
            message: self.message.as_bytes(),
        })
    }

    /// Encode one ST-terminated report. Write it to application output, not input.
    /// The encoder does not send bytes. Delimiters in display text become base64.
    pub fn encode_osc7501(&self) -> Result<String, ProgramReportError> {
        self.event()?;
        let state = match self.state {
            ProgramState::Idle => "idle",
            ProgramState::Working => "working",
            ProgramState::Done => "done",
            ProgramState::Blocked => "blocked",
            ProgramState::Error => "error",
        };
        let kind = self.kind.map(|kind| match kind {
            BlockedKind::Permission => "permission",
            BlockedKind::Question => "question",
            BlockedKind::Auth => "auth",
        });
        let mut length = "\x1b]7501;state=".len() + state.len() + "\x1b\\".len();
        for (key, value) in [("id", self.id), ("app", self.app)] {
            if !value.is_empty() {
                length += key.len() + 2 + value.len();
            }
        }
        for (key, value) in [("title", self.title), ("msg", self.message)] {
            if !value.is_empty() {
                // Validation bounds both inputs to small protocol constants.
                length += key.len() + 2 + base64::encoded_len(value.len(), true).unwrap();
            }
        }
        if let Some(kind) = kind {
            length += ":kind=".len() + kind.len();
        }
        if let Some(progress) = self.progress {
            length += ":progress=".len() + progress.checked_ilog10().unwrap_or(0) as usize + 1;
        }
        let mut output = String::with_capacity(length);
        output.push_str("\x1b]7501;state=");
        output.push_str(state);
        for (key, value) in [("id", self.id), ("app", self.app)] {
            if !value.is_empty() {
                write!(output, ":{key}={value}").expect("writing to a String");
            }
        }
        if let Some(kind) = kind {
            write!(output, ":kind={kind}").expect("writing to a String");
        }
        if let Some(progress) = self.progress {
            write!(output, ":progress={progress}").expect("writing to a String");
        }
        for (key, value) in [("title", self.title), ("msg", self.message)] {
            if !value.is_empty() {
                write!(output, ":{key}=").expect("writing to a String");
                STANDARD.encode_string(value, &mut output);
            }
        }
        output.push_str("\x1b\\");
        Ok(output)
    }

    /// Clear one program subtree. Empty ID clears all program records.
    /// This encodes an output report; it does not change a session itself.
    pub fn encode_clear_osc7501(id: &str) -> Result<String, ProgramReportError> {
        if program_id(id.as_bytes()).is_none() {
            return Err(ProgramReportError::InvalidId);
        }
        let mut output = String::with_capacity("\x1b]7501;state=clear:id=\x1b\\".len() + id.len());
        output.push_str("\x1b]7501;state=clear");
        if !id.is_empty() {
            output.push_str(":id=");
            output.push_str(id);
        }
        output.push_str("\x1b\\");
        Ok(output)
    }
}
