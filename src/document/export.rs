use super::{
    Boundary, Command, Document, ExecutionMetadata, ExecutionResult, Gaps, Output, Query,
    Reference, Screen, Unavailable,
};
use crate::{Result, ShellProtocol};
use serde::{Deserialize, Serialize};
use std::io::{self, Write};

/// Explicit host disclosure policy. The default exports metadata only.
/// Filtering happens before redaction, so query results can themselves reveal information.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportPrivacy {
    pub output: bool,
    pub screens: bool,
}

#[derive(Serialize)]
#[serde(tag = "status", content = "value", rename_all = "snake_case")]
enum ExportOutput<'a> {
    Available(&'a str),
    Unavailable(Unavailable),
}

#[derive(Serialize)]
#[serde(tag = "status", content = "value", rename_all = "snake_case")]
enum ExportScreen<'a> {
    Snapshot(&'a [u8]),
    Unavailable(Unavailable),
}

#[derive(Serialize)]
struct ExportCommand<'a> {
    reference: Reference,
    command_id: u64,
    protocol: ShellProtocol,
    boundary: Boundary,
    exit_code: Option<i32>,
    execution: ExecutionMetadata,
    result: ExecutionResult,
    output: ExportOutput<'a>,
    screen: ExportScreen<'a>,
}

impl<'a> ExportCommand<'a> {
    fn new(command: &'a Command, privacy: ExportPrivacy) -> Self {
        let output = match &command.output {
            Output::Available(text) if privacy.output => ExportOutput::Available(text),
            Output::Available(_) => ExportOutput::Unavailable(Unavailable::Privacy),
            Output::Unavailable(reason) => ExportOutput::Unavailable(*reason),
        };
        let screen = match &command.screen {
            Screen::Snapshot(bytes) if privacy.screens => ExportScreen::Snapshot(bytes),
            Screen::Snapshot(_) => ExportScreen::Unavailable(Unavailable::Privacy),
            Screen::Unavailable(reason) => ExportScreen::Unavailable(*reason),
        };
        let mut result = command.result();
        if !privacy.output && command.output.text().is_some() {
            result.diagnostics.output_unavailable = Some(Unavailable::Privacy);
        }
        Self {
            reference: command.reference,
            command_id: command.command_id,
            protocol: command.protocol,
            boundary: command.boundary,
            exit_code: command.exit_code,
            execution: command.execution,
            result,
            output,
            screen,
        }
    }
}

struct BoundedExport {
    bytes: Vec<u8>,
    limit: usize,
    exceeded: bool,
}

impl Write for BoundedExport {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.limit - self.bytes.len() {
            self.exceeded = true;
            return Err(io::Error::other("document export byte limit exceeded"));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Document {
    /// Serialize a filtered view, with independent output and snapshot disclosure.
    /// The byte limit bounds serialization, including escaping and snapshot encoding.
    /// There is no partial export on failure and no untrusted snapshot import.
    pub fn export_json(
        &self,
        query: &Query,
        privacy: ExportPrivacy,
        max_bytes: usize,
    ) -> Result<Vec<u8>> {
        use serde::ser::{SerializeSeq, SerializeStruct};
        struct Commands<'a> {
            document: &'a Document,
            query: &'a Query,
            privacy: ExportPrivacy,
        }
        impl Serialize for Commands<'_> {
            fn serialize<S: serde::Serializer>(
                &self,
                serializer: S,
            ) -> std::result::Result<S::Ok, S::Error> {
                let mut sequence = serializer.serialize_seq(None)?;
                for command in self.document.query(self.query) {
                    sequence.serialize_element(&ExportCommand::new(command, self.privacy))?;
                }
                sequence.end()
            }
        }
        struct Export<'a> {
            id: uuid::Uuid,
            gaps: &'a Gaps,
            commands: Commands<'a>,
        }
        impl Serialize for Export<'_> {
            fn serialize<S: serde::Serializer>(
                &self,
                serializer: S,
            ) -> std::result::Result<S::Ok, S::Error> {
                let mut export = serializer.serialize_struct("Document", 4)?;
                export.serialize_field("version", &1_u32)?;
                export.serialize_field("id", &self.id)?;
                export.serialize_field("gaps", self.gaps)?;
                export.serialize_field("commands", &self.commands)?;
                export.end()
            }
        }
        let mut writer = BoundedExport {
            bytes: Vec::new(),
            limit: max_bytes,
            exceeded: false,
        };
        let result = serde_json::to_writer(
            &mut writer,
            &Export {
                id: self.id,
                gaps: &self.gaps,
                commands: Commands {
                    document: self,
                    query,
                    privacy,
                },
            },
        );
        if writer.exceeded {
            return Err(crate::Error::new(
                crate::ErrorKind::LimitExceeded,
                "document export byte limit exceeded",
            ));
        }
        result?;
        Ok(writer.bytes)
    }
}
