use super::Session;
use crate::{FrameCell, FrameRow, ImagePlacement, Result};
use libghostty_vt::terminal::{CompressionActivity, CompressionMode, CompressionResult};
use std::{
    mem::size_of,
    num::NonZeroUsize,
    time::{Duration, Instant},
};

/// Native limits grow on demand. They do not reserve their configured capacity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionResourceLimits {
    /// None means unlimited. Native pruning works at complete-page granularity.
    /// Zero erases retained history and disables further scrollback.
    pub scrollback_bytes: Option<usize>,
    /// None means unlimited. Nonzero limits are approximate at native page granularity.
    pub scrollback_lines: Option<usize>,
    /// Applied separately to both primary and alternate screens. Zero disables images.
    pub image_bytes_per_screen: u64,
    /// Owned PTY queue ceiling. Existing queued bytes drain without loss after lowering it.
    /// None leaves the adaptive queue unconstrained. Allocated buffers can exceed this value.
    pub output_buffer_bytes: Option<NonZeroUsize>,
}

impl Default for SessionResourceLimits {
    fn default() -> Self {
        Self {
            scrollback_bytes: None,
            scrollback_lines: None,
            image_bytes_per_screen: u64::MAX,
            output_buffer_bytes: None,
        }
    }
}

/// An atomic observation of the owned PTY output queue, not the OS PTY buffer.
#[derive(Clone, Copy, Debug, Default)]
pub struct OutputBufferStats {
    pub queued_bytes: usize,
    /// Current adaptive backpressure threshold, bounded by max_bytes when configured.
    pub target_bytes: usize,
    pub max_bytes: Option<usize>,
    /// Rust buffer capacities, including reusable spares, excluding allocator overhead.
    pub allocated_buffer_bytes: usize,
    pub received_bytes: u64,
    pub backpressured: bool,
    /// Transitions into a full queue, not blocked OS writes or polling iterations.
    pub backpressure_events: u64,
    /// Time the queue has spent full, including the current interval.
    pub backpressure_duration: Duration,
}

/// Lifetime counters since this Session was constructed, including host-fed and replay output.
#[derive(Clone, Copy, Debug)]
pub struct SessionThroughput {
    pub ingested_bytes: u64,
    pub ingest_batches: u64,
    /// Time inside the VT write path, including synchronous callbacks.
    pub ingest_duration: Duration,
    pub observed_duration: Duration,
}

impl SessionThroughput {
    /// Lifetime wall-clock average. This includes idle time, not just parsing time.
    pub fn bytes_per_second(&self) -> Option<f64> {
        let seconds = self.observed_duration.as_secs_f64();
        (seconds > 0.0).then(|| self.ingested_bytes as f64 / seconds)
    }
}

pub(crate) struct ResourceCounters {
    started: Instant,
    bytes: u64,
    batches: u64,
    duration: Duration,
}

impl Default for ResourceCounters {
    fn default() -> Self {
        Self {
            started: Instant::now(),
            bytes: 0,
            batches: 0,
            duration: Duration::ZERO,
        }
    }
}

impl ResourceCounters {
    pub(crate) fn record_ingest(&mut self, bytes: usize, duration: Duration) {
        self.bytes = self.bytes.saturating_add(bytes as u64);
        self.batches = self.batches.saturating_add(1);
        self.duration = self.duration.saturating_add(duration);
    }

    fn snapshot(&self) -> SessionThroughput {
        SessionThroughput {
            ingested_bytes: self.bytes,
            ingest_batches: self.batches,
            ingest_duration: self.duration,
            observed_duration: self.started.elapsed(),
        }
    }
}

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

#[derive(Clone, Copy, Debug)]
pub struct SessionMemoryUsage {
    pub primary: ScreenMemoryAccounting,
    pub alternate: ScreenMemoryAccounting,
    pub compression_supported: bool,
    /// Capacities of materialized frame rows/cells/text, input encoding, title and cwd.
    /// Excludes allocator overhead, native render/search state, events, views and GPU resources.
    /// This is partial accounting, not an estimate of those omitted allocations.
    pub accounted_rust_capacity_bytes: usize,
    /// None for host transports and replay; host-side and kernel buffers are not measured.
    pub output: Option<OutputBufferStats>,
}

impl SessionMemoryUsage {
    pub fn native_page_resident_bytes(&self) -> u64 {
        self.primary
            .page_resident_bytes
            .saturating_add(self.alternate.page_resident_bytes)
    }

    pub fn native_image_bytes(&self) -> u64 {
        self.primary
            .image_bytes
            .saturating_add(self.alternate.image_bytes)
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

impl Session {
    pub fn resource_limits(&self) -> Result<SessionResourceLimits> {
        #[cfg(feature = "pty")]
        let output_buffer_bytes = self.pty.as_ref().and_then(|pty| pty.output_max_bytes());
        #[cfg(not(feature = "pty"))]
        let output_buffer_bytes = None;
        Ok(SessionResourceLimits {
            scrollback_bytes: self
                .terminal
                .scrollback_max_bytes()
                .map_err(|e| e.to_string())?,
            scrollback_lines: self
                .terminal
                .scrollback_max_lines()
                .map_err(|e| e.to_string())?,
            image_bytes_per_screen: self
                .terminal
                .kitty_image_storage_limit()
                .map_err(|e| e.to_string())?,
            output_buffer_bytes,
        })
    }

    /// Lowering native budgets can discard history and images immediately.
    /// A scheduler may further restrict these limits under its shared policy.
    pub fn set_resource_limits(&mut self, limits: SessionResourceLimits) -> Result<()> {
        self.terminal
            .set_scrollback_max_bytes(Some(limits.scrollback_bytes.unwrap_or(usize::MAX)))
            .map_err(|e| e.to_string())?;
        self.terminal
            .set_scrollback_max_lines(limits.scrollback_lines)
            .map_err(|e| e.to_string())?;
        self.terminal
            .set_kitty_image_storage_limit(Some(limits.image_bytes_per_screen))
            .map_err(|e| e.to_string())?;
        #[cfg(feature = "pty")]
        if let Some(pty) = &self.pty {
            pty.set_output_max_bytes(limits.output_buffer_bytes);
        }
        self.force_frame = true;
        self.changed();
        self.refresh()?;
        Ok(())
    }

    pub fn throughput(&self) -> SessionThroughput {
        self.resources.snapshot()
    }

    pub fn output_buffer_stats(&self) -> Option<OutputBufferStats> {
        #[cfg(feature = "pty")]
        if let Some(pty) = &self.pty {
            return Some(pty.output_stats());
        }
        None
    }

    /// Visits native pages without decompressing them. Query on demand, not after each write.
    pub fn memory_usage(&self) -> Result<SessionMemoryUsage> {
        let usage = self.terminal.memory_usage().map_err(|e| e.to_string())?;
        let frame = &self.renderer.frame;
        let mut rust_bytes = self
            .encoded
            .capacity()
            .saturating_add(self.title.capacity())
            .saturating_add(self.cwd.as_ref().map_or(0, String::capacity))
            .saturating_add(frame.preedit.capacity())
            .saturating_add(
                frame
                    .placements
                    .capacity()
                    .saturating_mul(size_of::<ImagePlacement>()),
            );
        for rows in [&frame.lines, &frame.overscan_lines] {
            rust_bytes =
                rust_bytes.saturating_add(rows.capacity().saturating_mul(size_of::<FrameRow>()));
            for row in rows {
                rust_bytes = rust_bytes
                    .saturating_add(row.cells.capacity().saturating_mul(size_of::<FrameCell>()));
                for cell in &row.cells {
                    rust_bytes = rust_bytes.saturating_add(cell.text.capacity());
                }
            }
        }
        Ok(SessionMemoryUsage {
            primary: usage.primary.into(),
            alternate: usage.alternate.into(),
            compression_supported: usage.compression_supported,
            accounted_rust_capacity_bytes: rust_bytes,
            output: self.output_buffer_stats(),
        })
    }

    /// One bounded native compression step. This preserves logical history and images.
    pub fn compress_scrollback(&mut self) -> Result<ScrollbackCompression> {
        match self
            .terminal
            .compress(CompressionMode::Incremental)
            .map_err(|e| e.to_string())?
        {
            CompressionResult::Unsupported => Ok(ScrollbackCompression::Unsupported),
            CompressionResult::Pending => Ok(ScrollbackCompression::Pending),
            CompressionResult::Complete => Ok(ScrollbackCompression::Complete),
            _ => Err("unsupported native compression result".into()),
        }
    }

    pub(crate) fn resource_activity(&self) -> Result<CompressionActivity> {
        self.terminal
            .compression_activity()
            .map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SessionOptions;

    #[test]
    fn memory_accounts_both_screens_and_does_not_double_count_compression() {
        let mut session = Session::replay(SessionOptions {
            columns: 8,
            rows: 2,
            ..Default::default()
        })
        .unwrap();
        session
            .feed(b"primary\r\nhistory\r\nthird\x1b[?1049halternate")
            .unwrap();
        let usage = session.memory_usage().unwrap();
        assert!(usage.primary.pages > 0);
        assert!(usage.alternate.pages > 0);
        assert_eq!(
            usage.native_page_resident_bytes(),
            usage.primary.page_resident_bytes + usage.alternate.page_resident_bytes
        );
        assert_eq!(
            usage.accounted_bytes(),
            usage.native_page_resident_bytes()
                + usage.native_image_bytes()
                + usage.accounted_rust_capacity_bytes as u64
        );
        assert!(usage.output.is_none());
        assert_eq!(
            session.throughput().ingested_bytes,
            b"primary\r\nhistory\r\nthird\x1b[?1049halternate".len() as u64
        );
    }

    #[test]
    fn disabling_history_uses_native_pruning_and_preserves_screen() {
        let mut session = Session::replay(SessionOptions {
            columns: 8,
            rows: 2,
            ..Default::default()
        })
        .unwrap();
        session.feed(b"old\r\nolder\r\ncurrent").unwrap();
        assert!(session.info().scrollback_rows > 0);
        let mut limits = session.resource_limits().unwrap();
        limits.scrollback_bytes = Some(0);
        limits.image_bytes_per_screen = 0;
        session.set_resource_limits(limits).unwrap();
        assert_eq!(session.info().scrollback_rows, 0);
        assert!(session.read("screen", "plain").unwrap().contains("current"));
        assert_eq!(session.resource_limits().unwrap().scrollback_bytes, Some(0));
        assert_eq!(session.resource_limits().unwrap().image_bytes_per_screen, 0);
    }

    #[test]
    fn image_accounting_and_disable_cover_both_native_screens() {
        let mut session = Session::replay(SessionOptions::default()).unwrap();
        session
            .feed(b"\x1b_Ga=t,f=24,s=1,v=1,i=1,q=2;AQID\x1b\\")
            .unwrap();
        session
            .feed(b"\x1b[?1049h\x1b_Ga=t,f=24,s=1,v=1,i=2,q=2;BAUG\x1b\\")
            .unwrap();
        let memory = session.memory_usage().unwrap();
        assert_eq!(memory.primary.image_bytes, 3);
        assert_eq!(memory.alternate.image_bytes, 3);
        let mut limits = session.resource_limits().unwrap();
        limits.image_bytes_per_screen = 0;
        session.set_resource_limits(limits).unwrap();
        assert_eq!(session.memory_usage().unwrap().native_image_bytes(), 0);
        session.feed(b"\x1b[?1049l").unwrap();
        assert_eq!(session.resource_limits().unwrap().image_bytes_per_screen, 0);
    }
}
