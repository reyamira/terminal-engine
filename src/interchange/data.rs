use super::{Disclosure, Exchange, Limits, Recording};
use crate::{Result, SemanticTimelineBatch, ShellProtocol, document, recording::Size};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, ops::Range, time::Duration};

/// Immutable history entry, independent of any live document or terminal.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Command {
    pub reference: document::Reference,
    pub command_id: u64,
    pub protocol: ShellProtocol,
    pub boundary: document::Boundary,
    pub exit_code: Option<i32>,
    pub output: document::Output,
    pub screen: Screen,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "status", content = "value", rename_all = "snake_case")]
pub enum Screen {
    Snapshot(Vec<u8>),
    Unavailable(document::Unavailable),
}

impl Command {
    pub(super) fn capture(command: &document::Command, disclosure: Disclosure) -> Self {
        Self {
            reference: command.reference,
            command_id: command.command_id,
            protocol: command.protocol,
            boundary: command.boundary,
            exit_code: command.exit_code,
            output: match &command.output {
                document::Output::Available(_) if !disclosure.command_output => {
                    document::Output::Unavailable(document::Unavailable::Privacy)
                }
                output => output.clone(),
            },
            screen: match &command.screen {
                document::Screen::Snapshot(bytes) if disclosure.native_snapshots => {
                    Screen::Snapshot(bytes.clone())
                }
                document::Screen::Unavailable(reason) => Screen::Unavailable(*reason),
                _ => Screen::Unavailable(document::Unavailable::Privacy),
            },
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct HistoryGaps {
    pub evicted_commands: u64,
    pub dropped_through: Option<document::Reference>,
    pub resets: u64,
    pub started_mid_command: bool,
    pub initial_state_unknown: bool,
}

impl From<document::Gaps> for HistoryGaps {
    fn from(gaps: document::Gaps) -> Self {
        Self {
            evicted_commands: gaps.evicted_commands,
            dropped_through: gaps.dropped_through,
            resets: gaps.resets,
            started_mid_command: gaps.started_mid_command,
            initial_state_unknown: gaps.initial_state_unknown,
        }
    }
}

/// Native IDs are scoped to the containing exchange, not globally meaningful.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ImageKey {
    pub id: u32,
    pub generation: u64,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PixelFormat {
    Rgb,
    Rgba,
}

/// Decoded pixels; importing does not access files, shared memory or a decoder.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Image {
    pub key: ImageKey,
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    pub pixels: Vec<u8>,
    pub placements: Vec<ImagePlacement>,
}

/// Viewport-relative placement at capture, not a live scrollback identity.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ImagePlacement {
    pub placement_id: u32,
    pub layer: String,
    pub z: i32,
    pub column: i32,
    pub row: i32,
    pub offset_x: u32,
    pub offset_y: u32,
    pub width: u32,
    pub height: u32,
    pub source_x: u32,
    pub source_y: u32,
    pub source_width: u32,
    pub source_height: u32,
}

impl ImagePlacement {
    pub(crate) fn validate(&self, width: u32, height: u32) -> Result<()> {
        // Destinations can be scaled or partly off-screen. Only the source
        // rectangle must fit inside the attachment's decoded pixel buffer.
        if !matches!(
            self.layer.as_str(),
            "below_background" | "below_text" | "above_text"
        ) || self.width == 0
            || self.height == 0
            || self.source_width == 0
            || self.source_height == 0
            || self
                .source_x
                .checked_add(self.source_width)
                .is_none_or(|end| end > width)
            || self
                .source_y
                .checked_add(self.source_height)
                .is_none_or(|end| end > height)
        {
            return Err(crate::Error::data("invalid exchange image placement"));
        }
        Ok(())
    }
}

impl Image {
    /// Copy a resource while its native visitor keeps the pixels alive.
    /// Only placements for this exact image generation are retained.
    pub fn capture(
        resource: &crate::ImageResource<'_>,
        placements: &[crate::ImagePlacement],
        limits: Limits,
    ) -> Result<Self> {
        let format = match resource.format {
            "rgb" => PixelFormat::Rgb,
            "rgba" => PixelFormat::Rgba,
            _ => return Err(crate::Error::data("unsupported exchange image format")),
        };
        validate_pixels(
            resource.width,
            resource.height,
            format,
            resource.pixels.len(),
        )?;
        if resource.pixels.len() > limits.max_image_bytes {
            return Err(crate::Error::invalid("exchange image byte limit exceeded"));
        }
        let placement_count = placements
            .iter()
            .filter(|placement| {
                placement.image_id == resource.id && placement.generation == resource.generation
            })
            .count();
        if placement_count > limits.max_image_placements {
            return Err(crate::Error::invalid(
                "exchange image placement limit exceeded",
            ));
        }
        Ok(Self {
            key: ImageKey {
                id: resource.id,
                generation: resource.generation,
            },
            width: resource.width,
            height: resource.height,
            format,
            pixels: resource.pixels.to_vec(),
            placements: placements
                .iter()
                .filter(|placement| {
                    placement.image_id == resource.id && placement.generation == resource.generation
                })
                .map(|placement| ImagePlacement {
                    placement_id: placement.placement_id,
                    layer: placement.layer.to_owned(),
                    z: placement.z,
                    column: placement.column,
                    row: placement.row,
                    offset_x: placement.offset_x,
                    offset_y: placement.offset_y,
                    width: placement.width,
                    height: placement.height,
                    source_x: placement.source_x,
                    source_y: placement.source_y,
                    source_width: placement.source_width,
                    source_height: placement.source_height,
                })
                .collect(),
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Annotation {
    /// Caller-owned stable identifier, unique in this exchange.
    pub id: String,
    pub target: AnnotationTarget,
    pub text: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AnnotationTarget {
    Session,
    Command {
        reference: document::Reference,
        /// UTF-8 byte range in retained command output, not character offsets.
        range: Option<Range<usize>>,
    },
    RecordingTime {
        at: Duration,
    },
    SemanticRevision {
        revision: u64,
    },
    Image {
        key: ImageKey,
    },
}

impl AnnotationTarget {
    pub(super) fn exists(
        &self,
        recording: Option<&Recording>,
        commands: &[Command],
        timeline: Option<&SemanticTimelineBatch>,
        images: &[Image],
    ) -> bool {
        match self {
            Self::Session => true,
            Self::Command { reference, range } => commands
                .binary_search_by_key(&reference.sequence, |command| command.reference.sequence)
                .ok()
                .and_then(|index| commands.get(index))
                .filter(|command| command.reference == *reference)
                .is_some_and(|command| {
                    range.as_ref().is_none_or(|range| {
                        command.output.text().is_some_and(|text| {
                            range.start <= range.end && text.get(range.clone()).is_some()
                        })
                    })
                }),
            Self::RecordingTime { at } => {
                recording.is_some_and(|recording| *at <= recording.duration())
            }
            Self::SemanticRevision { revision } => timeline.is_some_and(|timeline| {
                timeline
                    .entries
                    .binary_search_by_key(revision, |entry| entry.revision)
                    .is_ok()
            }),
            Self::Image { key } => images.iter().any(|image| image.key == *key),
        }
    }
}

pub(super) fn validate_size(size: Size, limits: Limits) -> Result<()> {
    crate::validate_size(size.columns, size.rows, size.cell_width, size.cell_height)?;
    let cells = (size.columns as usize).checked_mul(size.rows as usize);
    if size.columns > limits.max_columns
        || size.rows > limits.max_rows
        || cells.is_none_or(|cells| cells > limits.max_cells)
    {
        return Err(crate::Error::data(
            "exchange terminal dimension limit exceeded",
        ));
    }
    Ok(())
}

fn validate_pixels(width: u32, height: u32, format: PixelFormat, length: usize) -> Result<()> {
    let channels = match format {
        PixelFormat::Rgb => 3,
        PixelFormat::Rgba => 4,
    };
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|size| size.checked_mul(channels));
    if width == 0 || height == 0 || expected != Some(length) {
        return Err(crate::Error::data(
            "exchange image dimensions do not match pixel bytes",
        ));
    }
    Ok(())
}

impl Exchange {
    pub fn validate(&self, limits: Limits) -> Result<()> {
        validate_size(self.dimensions, limits)?;
        if self.commands.len() > limits.max_commands
            || self.images.len() > limits.max_images
            || self.annotations.len() > limits.max_annotations
            || self.metadata.len() > limits.max_metadata_entries
        {
            return Err(crate::Error::data("exchange item limit exceeded"));
        }
        let mut image_bytes = 0usize;
        if let Some(recording) = &self.recording {
            let (count, bytes) = recording.validate(limits)?;
            if count > limits.max_images - self.images.len() {
                return Err(crate::Error::data("exchange image count exceeded"));
            }
            image_bytes = bytes;
            if recording.initial_size != self.dimensions {
                return Err(crate::Error::data("exchange recording dimensions disagree"));
            }
        }
        if let Some(history) = &self.command_history {
            history.validate(limits)?;
        }
        let mut previous: Option<document::Reference> = None;
        for command in &self.commands {
            if previous.is_some_and(|previous| {
                previous.document != command.reference.document
                    || previous.sequence >= command.reference.sequence
            }) {
                return Err(crate::Error::data(
                    "exchange commands must have ordered references from one document",
                ));
            }
            if command.boundary != document::Boundary::Completed && command.exit_code.is_some() {
                return Err(crate::Error::data(
                    "incomplete exchange command has exit status",
                ));
            }
            previous = Some(command.reference);
        }
        if let Some(timeline) = &self.timeline {
            if timeline.entries.len() > limits.max_timeline_entries {
                return Err(crate::Error::data("exchange timeline limit exceeded"));
            }
            let mut previous = None;
            for entry in &timeline.entries {
                if previous.is_some_and(|revision| entry.revision <= revision)
                    || entry.revision < timeline.oldest_revision
                    || entry.revision > timeline.next_revision
                {
                    return Err(crate::Error::data("invalid exchange semantic revisions"));
                }
                previous = Some(entry.revision);
            }
        }
        let mut image_keys = HashSet::with_capacity(self.images.len());
        let mut placements = 0usize;
        for image in &self.images {
            if !image_keys.insert(image.key) {
                return Err(crate::Error::data("duplicate exchange image key"));
            }
            validate_pixels(image.width, image.height, image.format, image.pixels.len())?;
            placements = placements
                .checked_add(image.placements.len())
                .ok_or_else(|| crate::Error::data("exchange image placement count overflow"))?;
            if placements > limits.max_image_placements {
                return Err(crate::Error::data(
                    "exchange image placement limit exceeded",
                ));
            }
            for placement in &image.placements {
                placement.validate(image.width, image.height)?;
            }
            image_bytes = image_bytes
                .checked_add(image.pixels.len())
                .ok_or_else(|| crate::Error::data("exchange image byte count overflow"))?;
            if image_bytes > limits.max_image_bytes {
                return Err(crate::Error::data("exchange image byte limit exceeded"));
            }
        }
        let mut annotations = HashSet::with_capacity(self.annotations.len());
        for annotation in &self.annotations {
            if annotation.id.is_empty() || !annotations.insert(&annotation.id) {
                return Err(crate::Error::data(
                    "exchange annotation IDs must be nonempty and unique",
                ));
            }
            if !annotation.target.exists(
                self.recording.as_ref(),
                &self.commands,
                self.timeline.as_ref(),
                &self.images,
            ) {
                return Err(crate::Error::data(
                    "exchange annotation target is unavailable",
                ));
            }
        }
        Ok(())
    }
}
