use super::{LatencySummary, RenderOutcome, Telemetry, TelemetryMetrics};
use crate::{GraphicsCapabilities, Result, Session};
use std::time::{Duration, Instant};

/// Backend in use, not the requested fallback policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum GraphicsBackend {
    Cpu,
    NativeEgl,
    Wgpu,
}

/// Content-free snapshot. Query only on demand; this never reads back GPU pixels.
#[derive(Debug)]
#[non_exhaustive]
pub struct GraphicsReport {
    pub backend: GraphicsBackend,
    pub images: GraphicsCapabilities,
    /// Portable output pixel limit or native readback limit.
    pub max_pixels: u64,
    /// Actual configured mode, not the requested policy. None for offscreen output.
    #[cfg(feature = "render-gpu")]
    pub presentation: Option<wgpu::PresentMode>,
    #[cfg(feature = "render-gpu")]
    pub memory: Option<crate::wgpu_renderer::GpuMemoryUsage>,
    /// Available when the host enabled `GpuRenderer::set_performance_tracking`.
    #[cfg(feature = "render-gpu")]
    pub pipeline: Option<crate::wgpu_renderer::PipelinePerformanceStats>,
}

impl GraphicsReport {
    #[cfg(feature = "render-cpu")]
    pub fn cpu(session: &Session, options: &crate::headless::RenderOptions) -> Result<Self> {
        Ok(Self {
            backend: GraphicsBackend::Cpu,
            images: session.graphics_capabilities()?,
            max_pixels: options.max_pixels,
            #[cfg(feature = "render-gpu")]
            presentation: None,
            #[cfg(feature = "render-gpu")]
            memory: None,
            #[cfg(feature = "render-gpu")]
            pipeline: None,
        })
    }

    /// Pass the current application-owned surface configuration, if presenting.
    #[cfg(feature = "render-gpu")]
    pub fn gpu(
        session: &Session,
        renderer: &crate::wgpu_renderer::GpuRenderer,
        surface: Option<&wgpu::SurfaceConfiguration>,
    ) -> Result<Self> {
        Ok(Self {
            backend: GraphicsBackend::Wgpu,
            images: session.graphics_capabilities()?,
            max_pixels: renderer.options().max_pixels,
            presentation: surface.map(|config| config.present_mode),
            memory: Some(renderer.memory_usage()),
            pipeline: renderer.performance_stats(),
        })
    }

    /// Snapshot the current backend after any fallback, without retaining the session.
    #[cfg(feature = "render-cpu")]
    pub fn renderer(session: &Session, renderer: &crate::rendering::Renderer) -> Result<Self> {
        #[cfg(feature = "render-gpu")]
        if let Some(gpu) = renderer.portable_gpu() {
            return Self::gpu(session, gpu, None);
        }
        let mut report = Self::cpu(session, &renderer.options().cpu)?;
        if renderer.gpu_backend() == Some(crate::rendering::GpuBackend::Native) {
            report.backend = GraphicsBackend::NativeEgl;
        }
        Ok(report)
    }
}

/// Optional per-surface recorder. Use one consistent boundary (for example,
/// presentation feedback, not a mixture of feedback and queue submissions).
pub struct FramePacing {
    previous: Option<Instant>,
    intervals: LatencySummary,
    recorder: Telemetry,
}

impl Default for FramePacing {
    fn default() -> Self {
        Self {
            previous: None,
            intervals: LatencySummary::default(),
            recorder: Telemetry::new(0).expect("zero trace capacity is valid"),
        }
    }
}

impl FramePacing {
    /// Record work time separately from the interval between successful frames.
    pub fn record(&mut self, outcome: RenderOutcome, elapsed: Duration, at: Instant) {
        if outcome == RenderOutcome::Presented {
            if let Some(previous) = self.previous {
                if let Some(interval) = at.checked_duration_since(previous) {
                    self.intervals.record(interval);
                } else {
                    return;
                }
            }
            self.previous = Some(at);
        }
        self.recorder.record_render(outcome, elapsed);
    }

    /// Exclude time spent hidden, suspended or waiting for a replacement surface.
    pub fn pause(&mut self) {
        self.previous = None;
    }

    pub fn intervals(&self) -> LatencySummary {
        self.intervals
    }

    pub fn metrics(&self) -> TelemetryMetrics {
        self.recorder.metrics()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "render-cpu")]
    #[test]
    fn report_reflects_disabled_images_and_cpu_pixel_limit() {
        use crate::{ImagePolicy, SessionOptions, rendering};
        let session = Session::replay(
            SessionOptions::default()
                .with_image_policy(ImagePolicy::default().with_storage_limit(0)),
        )
        .unwrap();
        let mut options = rendering::RenderOptions::default();
        options.cpu.max_pixels = 2_000_000;
        let renderer = rendering::Renderer::new(rendering::RenderPolicy::Cpu, options).unwrap();
        let report = GraphicsReport::renderer(&session, &renderer).unwrap();
        assert_eq!(report.backend, GraphicsBackend::Cpu);
        assert_eq!(report.max_pixels, 2_000_000);
        assert!(!report.images.enabled);
    }

    #[test]
    fn skipped_frames_and_pauses_do_not_create_false_intervals() {
        let mut pacing = FramePacing::default();
        let start = Instant::now();
        let work = Duration::from_millis(1);
        pacing.record(RenderOutcome::Presented, work, start);
        pacing.record(RenderOutcome::Skipped, work, start + work);
        pacing.record(RenderOutcome::Presented, work, start + work * 16);
        pacing.pause();
        pacing.record(
            RenderOutcome::Presented,
            work,
            start + Duration::from_secs(5),
        );
        assert_eq!(pacing.intervals().samples, 1);
        assert_eq!(pacing.intervals().total_nanos, 16_000_000);
        assert_eq!(pacing.metrics().events.skipped_frames, 1);
        assert_eq!(pacing.metrics().events.rendered_frames, 3);
    }
}
