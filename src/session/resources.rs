use super::Session;
use crate::{Frame, FrameCell, FrameRow, ImagePlacement, Result};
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

impl SessionResourceLimits {
    pub(super) fn apply_native(
        &self,
        terminal: &mut libghostty_vt::Terminal<'_, '_>,
    ) -> Result<()> {
        crate::vt::apply_limits(
            terminal,
            self.scrollback_bytes,
            self.scrollback_lines,
            self.image_bytes_per_screen,
        )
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

/// Attached views only. Shared native replicas contribute once, not once per view.
#[derive(Clone, Copy, Debug, Default)]
pub struct ViewMemoryAccounting {
    pub count: usize,
    pub native_page_resident_bytes: u64,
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
    pub(super) fn include(&mut self, terminal: &mut libghostty_vt::Terminal<'_, '_>) -> Result<()> {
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

pub(super) fn frame_capacity_bytes(frame: &Frame) -> usize {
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
    pub fn resource_limits(&self) -> Result<SessionResourceLimits> {
        #[cfg(feature = "pty")]
        let output_buffer_bytes = self.pty.as_ref().and_then(|pty| pty.output_max_bytes());
        #[cfg(not(feature = "pty"))]
        let output_buffer_bytes = None;
        Ok(SessionResourceLimits {
            scrollback_bytes: self.terminal.scrollback_max_bytes()?,
            scrollback_lines: self.terminal.scrollback_max_lines()?,
            image_bytes_per_screen: self.terminal.kitty_image_storage_limit()?,
            output_buffer_bytes,
        })
    }

    /// Lowering native budgets can discard history and images immediately.
    /// A scheduler may further restrict these limits under its shared policy.
    pub fn set_resource_limits(&mut self, limits: SessionResourceLimits) -> Result<()> {
        limits.apply_native(&mut self.terminal)?;
        self.views.set_resource_limits(&limits);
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

    /// Visits source and attached-view pages without decompressing them.
    /// Also visits retained frame cells and recording events/checkpoints. Query on demand, not after each write.
    pub fn memory_usage(&self) -> Result<SessionMemoryUsage> {
        let usage = self.terminal.memory_usage()?;
        let views = self.views.memory_usage()?;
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
    fn attached_views_account_frames_and_release_native_storage_after_drop() {
        let mut session = Session::replay(SessionOptions {
            columns: 12,
            rows: 2,
            ..Default::default()
        })
        .unwrap();
        session.feed(b"first\r\nsecond\r\nthird").unwrap();
        let mut first = session.view().unwrap();
        let mut second = session.view().unwrap();
        first.frame().unwrap();
        second.frame().unwrap();
        let both = session.memory_usage().unwrap();
        assert_eq!(both.views.count, 2);
        assert!(both.views.native_page_resident_bytes > 0);
        let first_frame_bytes = frame_capacity_bytes(first.frame().unwrap());
        let second_frame_bytes = frame_capacity_bytes(second.frame().unwrap());
        assert!(both.views.accounted_rust_capacity_bytes >= first_frame_bytes + second_frame_bytes);
        assert_eq!(
            both.native_page_resident_bytes(),
            both.primary.page_resident_bytes
                + both.alternate.page_resident_bytes
                + both.views.native_page_resident_bytes
        );

        second.scroll(crate::ScrollNavigation::Top).unwrap();
        second.frame().unwrap();
        let detached = session.memory_usage().unwrap();
        assert!(detached.views.native_page_resident_bytes > both.views.native_page_resident_bytes);
        drop(second);
        let one = session.memory_usage().unwrap();
        assert_eq!(one.views.count, 1);
        assert_eq!(
            one.views.native_page_resident_bytes,
            both.views.native_page_resident_bytes
        );
        assert!(
            detached.views.accounted_rust_capacity_bytes
                >= one.views.accounted_rust_capacity_bytes + second_frame_bytes
        );
        drop(first);
        let none = session.memory_usage().unwrap();
        assert_eq!(none.views.count, 0);
        assert_eq!(none.views.native_page_resident_bytes, 0);
        assert_eq!(none.views.native_image_bytes, 0);
        assert!(none.accounted_bytes() < one.accounted_bytes());
    }

    #[test]
    fn memory_counts_retained_frame_string_capacity_not_only_text_length() {
        let mut session = Session::replay(SessionOptions {
            columns: 2,
            rows: 1,
            ..Default::default()
        })
        .unwrap();
        session.frame().unwrap();
        let before = session.memory_usage().unwrap();
        let frame = &mut session.renderer.frame;
        let preedit_before = frame.preedit.capacity();
        frame.preedit.reserve(128);
        let preedit_added = frame.preedit.capacity() - preedit_before;
        let cell = &mut frame.lines[0].cells[0];
        let text_before = cell.text.capacity();
        cell.text.reserve(64);
        let text_added = cell.text.capacity() - text_before;
        let after = session.memory_usage().unwrap();
        assert_eq!(
            after.accounted_rust_capacity_bytes - before.accounted_rust_capacity_bytes,
            preedit_added + text_added
        );
    }

    #[cfg(feature = "recording")]
    #[test]
    fn active_recording_accounts_checkpoints_and_releases_capacity_when_taken() {
        let mut session = Session::replay(SessionOptions {
            columns: 8,
            rows: 2,
            ..Default::default()
        })
        .unwrap();
        let before = session.memory_usage().unwrap();
        session
            .start_recording(crate::recording::Options {
                checkpoint_interval: Duration::ZERO,
                ..Default::default()
            })
            .unwrap();
        let started = session.memory_usage().unwrap();
        assert!(started.accounted_rust_capacity_bytes > before.accounted_rust_capacity_bytes);
        session.feed(b"retained output").unwrap();
        let recording = session.memory_usage().unwrap();
        let retained = session
            .effects
            .borrow()
            .recording
            .as_ref()
            .unwrap()
            .heap_capacity_bytes()
            + size_of::<crate::recording::SessionRecorder>();
        assert!(recording.accounted_rust_capacity_bytes > started.accounted_rust_capacity_bytes);
        let timeline = session.stop_recording().unwrap();
        assert!(timeline.checkpoints().len() >= 2);
        let stopped = session.memory_usage().unwrap();
        assert_eq!(
            recording.accounted_rust_capacity_bytes - stopped.accounted_rust_capacity_bytes,
            retained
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
        let _view = session.view().unwrap();
        let memory = session.memory_usage().unwrap();
        assert_eq!(memory.primary.image_bytes, 3);
        assert_eq!(memory.alternate.image_bytes, 3);
        assert_eq!(memory.views.native_image_bytes, 6);
        assert_eq!(memory.native_image_bytes(), 12);
        let mut limits = session.resource_limits().unwrap();
        limits.image_bytes_per_screen = 0;
        session.set_resource_limits(limits).unwrap();
        assert_eq!(session.memory_usage().unwrap().native_image_bytes(), 0);
        session.feed(b"\x1b[?1049l").unwrap();
        assert_eq!(session.resource_limits().unwrap().image_bytes_per_screen, 0);
    }
}
