use super::OutputBufferStats;
use crate::session::Session;
use crate::{Frame, FrameCell, FrameRow, ImagePlacement, Result};
use libghostty_vt::terminal::{CompressionActivity, CompressionMode, CompressionResult};
use std::mem::size_of;

/// Native page and decoded-image accounting, not process RSS or total session allocation.
#[derive(Clone, Copy, Debug, Default)]
pub struct ScreenMemoryAccounting {
    pub pages: u64,
    pub page_virtual_bytes: u64,
    pub page_resident_bytes: u64,
    pub compressed_pages: u64,
    /// Already included in page_resident_bytes; do not add it again.
    pub compressed_bytes: u64,
    /// Decoded image data; not included in page_resident_bytes.
    pub image_bytes: u64,
}

impl From<libghostty_vt::terminal::ScreenMemoryUsage> for ScreenMemoryAccounting {
    fn from(value: libghostty_vt::terminal::ScreenMemoryUsage) -> Self {
        Self {
            pages: value.pages,
            page_virtual_bytes: value.virtual_bytes,
            page_resident_bytes: value.resident_bytes,
            compressed_pages: value.compressed_pages,
            compressed_bytes: value.compressed_bytes,
            image_bytes: value.image_bytes,
        }
    }
}

/// Attached views only. Shared native replicas contribute once, not once per view.
#[derive(Clone, Copy, Debug, Default)]
pub struct ViewMemoryAccounting {
    pub count: usize,
    pub native_page_resident_bytes: u64,
    /// Additional image bytes, excluding roots shared with the source or another replica.
    pub native_image_bytes: u64,
    /// View frame, subscription and replica capacities, excluding native render/search state.
    /// Already included in SessionMemoryUsage::accounted_rust_capacity_bytes.
    pub accounted_rust_capacity_bytes: usize,
}

#[derive(Clone, Copy, Debug)]
pub struct SessionMemoryUsage {
    pub primary: ScreenMemoryAccounting,
    pub alternate: ScreenMemoryAccounting,
    pub compression_supported: bool,
    pub views: ViewMemoryAccounting,
    /// Capacities of source and view frames, input encoding, title, cwd, and active recording.
    /// Includes view subscriptions and replica storage. Recording includes event payloads and checkpoints.
    /// Excludes allocator overhead, other native state, event queues, host buffers and GPU resources.
    /// This is partial accounting, not an estimate of the omitted allocations or process RSS.
    pub accounted_rust_capacity_bytes: usize,
    /// None for host transports and replay; host-side and kernel buffers are not measured.
    pub output: Option<OutputBufferStats>,
}

impl SessionMemoryUsage {
    /// Source and attached-view native pages. Shared replicas contribute once.
    pub fn native_page_resident_bytes(&self) -> u64 {
        self.primary
            .page_resident_bytes
            .saturating_add(self.alternate.page_resident_bytes)
            .saturating_add(self.views.native_page_resident_bytes)
    }

    /// Source and attached-view decoded images. Shared replicas contribute once.
    pub fn native_image_bytes(&self) -> u64 {
        self.primary
            .image_bytes
            .saturating_add(self.alternate.image_bytes)
            .saturating_add(self.views.native_image_bytes)
    }

    /// Sum of measured components only. This is not total memory consumption or RSS.
    pub fn accounted_bytes(&self) -> u64 {
        self.native_page_resident_bytes()
            .saturating_add(self.native_image_bytes())
            .saturating_add(self.accounted_rust_capacity_bytes as u64)
            .saturating_add(
                self.output
                    .map_or(0, |stats| stats.allocated_buffer_bytes as u64),
            )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollbackCompression {
    Unsupported,
    Pending,
    Complete,
}

impl ScrollbackCompression {
    /// Visit each terminal once. Any pending work needs another scheduler turn,
    /// even when another terminal cannot compress its history.
    pub(in crate::runtime::session) fn include(
        &mut self,
        terminal: &mut libghostty_vt::Terminal<'_, '_>,
    ) -> Result<()> {
        match terminal.compress(CompressionMode::Incremental)? {
            CompressionResult::Pending => *self = Self::Pending,
            CompressionResult::Unsupported => {
                if *self != Self::Pending {
                    *self = Self::Unsupported;
                }
            }
            CompressionResult::Complete => {}
            _ => return Err("unsupported native compression result".into()),
        }
        Ok(())
    }
}

pub(in crate::runtime::session) fn frame_capacity_bytes(frame: &Frame) -> usize {
    let mut bytes = frame.preedit.capacity().saturating_add(
        frame
            .placements
            .capacity()
            .saturating_mul(size_of::<ImagePlacement>()),
    );
    for rows in [&frame.lines, &frame.overscan_lines] {
        bytes = bytes.saturating_add(rows.capacity().saturating_mul(size_of::<FrameRow>()));
        for row in rows {
            bytes =
                bytes.saturating_add(row.cells.capacity().saturating_mul(size_of::<FrameCell>()));
            for cell in &row.cells {
                bytes = bytes.saturating_add(cell.text.capacity());
            }
        }
    }
    bytes
}

impl Session {
    /// Visits source and attached-view pages without decompressing them.
    /// Also visits retained frame cells and recording events/checkpoints. Query on demand, not after each write.
    pub fn memory_usage(&self) -> Result<SessionMemoryUsage> {
        let usage = self.terminal.memory_usage()?;
        let views = self.views.memory_usage(&self.terminal)?;
        let rust_bytes = self
            .encoded
            .capacity()
            .saturating_add(self.title.capacity())
            .saturating_add(self.cwd.as_ref().map_or(0, String::capacity))
            .saturating_add(frame_capacity_bytes(&self.renderer.frame))
            .saturating_add(self.renderer.scratch_capacity_bytes())
            .saturating_add(views.accounted_rust_capacity_bytes);
        #[cfg(feature = "recording")]
        let rust_bytes =
            rust_bytes.saturating_add(self.effects.borrow().recording.as_ref().map_or(
                0,
                |recorder| {
                    size_of::<crate::recording::SessionRecorder>()
                        .saturating_add(recorder.heap_capacity_bytes())
                },
            ));
        Ok(SessionMemoryUsage {
            primary: usage.primary.into(),
            alternate: usage.alternate.into(),
            compression_supported: usage.compression_supported,
            views,
            accounted_rust_capacity_bytes: rust_bytes,
            output: self.output_buffer_stats(),
        })
    }

    /// One bounded native compression step for the source and each unique attached-view replica.
    /// This preserves logical history and images.
    pub fn compress_scrollback(&mut self) -> Result<ScrollbackCompression> {
        let mut status = ScrollbackCompression::Complete;
        status.include(&mut self.terminal)?;
        self.views.compress_scrollback(&mut status)?;
        Ok(status)
    }

    pub(crate) fn resource_activity(&self) -> Result<CompressionActivity> {
        self.terminal
            .compression_activity()
            .map_err(crate::Error::from)
    }
}
