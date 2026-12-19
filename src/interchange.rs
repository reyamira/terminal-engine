//! Versioned, bounded session exchange. Imported reports are data, never grants.
//!
//! Portable playback uses visible ANSI plus byte-exact events. Native state is
//! optional and requires a separate, explicit trust decision at restoration.
//! SHA-256 detects corruption; it does not authenticate the sender.

mod codec;
mod data;
mod history;
mod recording;
#[cfg(test)]
mod tests;

pub use data::{
    Annotation, AnnotationTarget, Command, HistoryGaps, Image, ImageKey, ImagePlacement,
    PixelFormat, Screen,
};
pub use history::{CommandBoundary, CommandHistory, CommandObservation, PromptObservation};
pub use recording::{NativeState, Recording, Replay};

use crate::{Result, SemanticTimelineBatch, document, recording::Size};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Version of the exchange envelope and its JSON payload schema.
pub const FORMAT_VERSION: u32 = 2;

/// Category-level disclosure. All sensitive categories require explicit opt-in.
/// These controls do not find secrets within an allowed category.
#[derive(Clone, Copy, Debug, Default)]
pub struct Disclosure {
    /// Includes raw terminal output, OSC reports, markers and in-band image data.
    pub recording: bool,
    pub input: bool,
    /// Includes hidden screens, scrollback, images and parser continuation.
    pub native_snapshots: bool,
    pub command_output: bool,
    pub semantic_timeline: bool,
    pub metadata: bool,
    /// Controls detached images and acquired recording pixels, not inline output.
    pub images: bool,
    pub annotations: bool,
}

/// Hard import/export budgets. The byte limit applies before JSON decoding.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub max_bytes: usize,
    pub max_columns: u32,
    pub max_rows: u32,
    pub max_cells: usize,
    pub max_events: usize,
    pub max_commands: usize,
    pub max_timeline_entries: usize,
    pub max_images: usize,
    pub max_image_bytes: usize,
    pub max_image_placements: usize,
    pub max_annotations: usize,
    pub max_metadata_entries: usize,
    pub max_duration: std::time::Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_bytes: 64 * 1024 * 1024,
            max_columns: 4096,
            max_rows: 4096,
            max_cells: 1024 * 1024,
            max_events: 100_000,
            max_commands: 10_000,
            max_timeline_entries: 4096,
            max_images: 128,
            max_image_bytes: 16 * 1024 * 1024,
            max_image_placements: 4096,
            max_annotations: 10_000,
            max_metadata_entries: 256,
            max_duration: std::time::Duration::from_secs(7 * 24 * 60 * 60),
        }
    }
}

/// Reports categories removed during any export in this archive's lineage.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct Redactions {
    pub recording: bool,
    pub input: bool,
    pub native_snapshots: bool,
    pub command_output: bool,
    pub semantic_timeline: bool,
    pub metadata: bool,
    pub images: bool,
    pub annotations: bool,
}

/// Owned, portable session data. Editing it grants no terminal or host authority.
/// Call `export` to apply disclosure rules and integrity-protect the result.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Exchange {
    pub dimensions: Size,
    pub recording: Option<Recording>,
    pub commands: Vec<Command>,
    pub command_history: Option<CommandHistory>,
    pub history_gaps: Option<HistoryGaps>,
    pub timeline: Option<SemanticTimelineBatch>,
    pub metadata: BTreeMap<String, String>,
    pub images: Vec<Image>,
    pub annotations: Vec<Annotation>,
    pub redactions: Redactions,
}

impl Exchange {
    pub fn new(dimensions: Size) -> Self {
        Self {
            dimensions,
            recording: None,
            commands: Vec::new(),
            command_history: None,
            history_gaps: None,
            timeline: None,
            metadata: BTreeMap::new(),
            images: Vec::new(),
            annotations: Vec::new(),
            redactions: Redactions::default(),
        }
    }

    /// Capture only allowed content; skipped content is not copied first.
    /// Command references and explicit history gaps survive output redaction.
    pub fn capture(
        dimensions: Size,
        recording: Option<&crate::recording::Recording>,
        document: Option<&document::Document>,
        timeline: Option<&SemanticTimelineBatch>,
        disclosure: Disclosure,
        limits: Limits,
    ) -> Result<Self> {
        let mut exchange = Self::new(dimensions);
        if let Some(recording) = recording {
            if disclosure.recording {
                exchange.dimensions = recording.initial_size();
                exchange.recording = Some(Recording::capture(recording, disclosure, limits)?);
                exchange.redactions.images = !disclosure.images
                    && recording.events().iter().any(|event| {
                        matches!(event.kind, crate::recording::Event::OutputWithImages { .. })
                    });
                exchange.redactions.input = !disclosure.input
                    && recording
                        .events()
                        .iter()
                        .any(|event| matches!(event.kind, crate::recording::Event::Input { .. }));
                exchange.redactions.native_snapshots = !disclosure.native_snapshots;
            } else {
                exchange.redactions.recording = true;
            }
        }
        if let Some(document) = document {
            if document.commands().len() > limits.max_commands {
                return Err(crate::Error::invalid("exchange command limit exceeded"));
            }
            let retained_bytes = document.commands().try_fold(0usize, |total, command| {
                let output = if disclosure.command_output {
                    command.output.text().map_or(0, str::len)
                } else {
                    0
                };
                let screen = match &command.screen {
                    document::Screen::Snapshot(bytes) if disclosure.native_snapshots => bytes.len(),
                    _ => 0,
                };
                total.checked_add(output)?.checked_add(screen)
            });
            if retained_bytes.is_none_or(|bytes| bytes > limits.max_bytes) {
                return Err(crate::Error::invalid(
                    "exchange command byte limit exceeded",
                ));
            }
            exchange.history_gaps = Some(document.gaps().into());
            exchange.commands = document
                .commands()
                .map(|command| Command::capture(command, disclosure))
                .collect();
            exchange.redactions.command_output = !disclosure.command_output;
            exchange.redactions.native_snapshots = !disclosure.native_snapshots;
        }
        if let Some(timeline) = timeline {
            if disclosure.semantic_timeline {
                if timeline.entries.len() > limits.max_timeline_entries {
                    return Err(crate::Error::invalid("exchange timeline limit exceeded"));
                }
                exchange.timeline = Some(timeline.clone());
            } else {
                exchange.redactions.semantic_timeline = true;
            }
        }
        exchange.validate(limits)?;
        Ok(exchange)
    }

    /// Consume the archive so redaction needs no duplicate payload buffers.
    pub fn export(mut self, disclosure: Disclosure, limits: Limits) -> Result<Vec<u8>> {
        self.redact(disclosure);
        self.validate(limits)?;
        codec::encode(&self, limits.max_bytes)
    }

    /// Verify the envelope before decoding. This does not decode native snapshots.
    pub fn import(bytes: &[u8], limits: Limits) -> Result<Self> {
        let exchange = codec::decode(bytes, limits.max_bytes)?;
        exchange.validate(limits)?;
        Ok(exchange)
    }

    /// Remove disallowed categories, including dangling annotation targets.
    /// Redaction does not promise memory erasure or remove secrets from allowed data.
    pub fn redact(&mut self, disclosure: Disclosure) {
        if !disclosure.recording {
            self.redactions.recording |= self.recording.take().is_some();
        }
        if let Some(recording) = &mut self.recording {
            if !disclosure.images {
                self.redactions.images |= recording.strip_images();
            }
            if !disclosure.input {
                let before = recording.events.len();
                recording
                    .events
                    .retain(|event| !matches!(event.kind, crate::recording::Event::Input { .. }));
                self.redactions.input |= before != recording.events.len();
            }
            if !disclosure.native_snapshots {
                self.redactions.native_snapshots |= recording.native_initial.take().is_some();
            }
        }
        for command in &mut self.commands {
            if !disclosure.command_output
                && matches!(command.output, document::Output::Available(_))
            {
                command.output = document::Output::Unavailable(document::Unavailable::Privacy);
                self.redactions.command_output = true;
            }
            if !disclosure.native_snapshots && matches!(command.screen, Screen::Snapshot(_)) {
                command.screen = Screen::Unavailable(document::Unavailable::Privacy);
                self.redactions.native_snapshots = true;
            }
        }
        if !disclosure.semantic_timeline {
            self.redactions.semantic_timeline |= self.timeline.take().is_some();
        }
        if !disclosure.metadata {
            self.redactions.metadata |= !self.metadata.is_empty();
            self.metadata.clear();
        }
        if !disclosure.images {
            self.redactions.images |= !self.images.is_empty();
            self.images.clear();
        }
        let before = self.annotations.len();
        if disclosure.annotations {
            let recording = self.recording.as_ref();
            let commands = &self.commands;
            let timeline = self.timeline.as_ref();
            let images = &self.images;
            self.annotations.retain(|annotation| {
                annotation
                    .target
                    .exists(recording, commands, timeline, images)
            });
        } else {
            self.annotations.clear();
        }
        self.redactions.annotations |= before != self.annotations.len();
    }
}
