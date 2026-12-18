//! Opt-in CPU measurements. No device queries, GPU waits, or clocks when disabled.
use super::GpuRenderer;
use std::{
    cell::Cell,
    rc::Rc,
    time::{Duration, Instant},
};

/// Cumulative CPU work and encoded-work counters for one renderer.
///
/// These values do not measure GPU execution, submission, surface acquisition,
/// display refresh, or scanout. Failed or discarded encodes still count work.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PipelinePerformanceStats {
    /// Texture allocation, RGB expansion, queue write, and image binding creation.
    /// Excludes image decoding and GPU transfer completion.
    pub image_upload_cpu: Duration,
    /// Scene preparation, glyph work, and terminal command encoding after image update.
    /// Excludes source image upload and presentation encoding.
    pub composition_cpu: Duration,
    /// Presentation validation, resource preparation, and command encoding.
    pub presentation_encode_cpu: Duration,
    /// Newly uploaded source image textures, including replacements.
    pub image_uploads: u64,
    /// RGBA bytes passed to queue.write_texture for source images.
    pub image_upload_bytes: u64,
    /// Source textures reused during image resource validation, including shared hits.
    /// Unchanged frames that skip resource validation do not increment this count.
    pub image_cache_hits: u64,
    /// Composition attempts after image update, including unchanged scenes.
    pub composition_updates: u64,
    /// Rows selected for repaint across composition attempts.
    pub dirty_rows: u64,
    /// Nonempty presentation encodes, including retained damage and positioned copies.
    pub presentation_calls: u64,
    /// Rectangles encoded for presentation, after clipping.
    pub presentation_regions: u64,
    /// Sum of encoded presentation rectangle areas; overlapping areas count again.
    pub presentation_pixels: u64,
}

#[derive(Default)]
pub(super) struct Performance(Cell<Option<PipelinePerformanceStats>>);

#[derive(Clone, Copy)]
pub(super) enum Stage {
    ImageUpload,
    Composition,
    Presentation,
}

pub(super) struct Measurement {
    performance: Rc<Performance>,
    stage: Stage,
    started: Instant,
}

impl Performance {
    pub(super) fn start(self: &Rc<Self>, stage: Stage) -> Option<Measurement> {
        self.0.get()?;
        Some(Measurement {
            performance: self.clone(),
            stage,
            started: Instant::now(),
        })
    }

    pub(super) fn update(&self, update: impl FnOnce(&mut PipelinePerformanceStats)) {
        if let Some(mut stats) = self.0.get() {
            update(&mut stats);
            self.0.set(Some(stats));
        }
    }
}

impl Drop for Measurement {
    fn drop(&mut self) {
        let elapsed = self.started.elapsed();
        self.performance.update(|stats| {
            let duration = match self.stage {
                Stage::ImageUpload => &mut stats.image_upload_cpu,
                Stage::Composition => &mut stats.composition_cpu,
                Stage::Presentation => &mut stats.presentation_encode_cpu,
            };
            *duration = duration.saturating_add(elapsed);
        });
    }
}

impl GpuRenderer {
    /// Enable CPU pipeline measurements, or disable them and discard the counters.
    /// Changing this setting resets the counters. Disabled by default.
    pub fn set_performance_tracking(&mut self, enabled: bool) {
        self.performance
            .0
            .set(enabled.then(PipelinePerformanceStats::default));
    }

    /// Read cumulative measurements, or `None` when tracking is disabled.
    pub fn performance_stats(&self) -> Option<PipelinePerformanceStats> {
        self.performance.0.get()
    }

    /// Read and reset measurements without changing whether tracking is enabled.
    pub fn take_performance_stats(&self) -> Option<PipelinePerformanceStats> {
        self.performance.0.replace(
            self.performance
                .0
                .get()
                .map(|_| PipelinePerformanceStats::default()),
        )
    }
}
