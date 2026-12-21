//! Presentation-only DEC synchronized-output holds. VT capture keeps running.

use super::{Source, SourceIdentity};
use crate::Result;
use std::time::Duration;
use web_time::Instant;

/// Latest synchronized-output state observed by a portable renderer.
#[derive(Clone, Copy, Debug, Default)]
pub struct SynchronizedOutputState {
    /// The source currently requests a presentation hold.
    pub active: bool,
    /// Fixed fail-safe wake time. Service this deadline even while hidden.
    pub deadline: Option<Instant>,
    /// The last hold ended because its fail-safe deadline expired.
    pub timed_out: bool,
}

#[derive(Clone, Copy)]
pub(crate) struct SyncMetadata {
    active: bool,
    epoch: Option<u64>,
    started: Option<Instant>,
}

impl SyncMetadata {
    pub(crate) fn detached(active: bool) -> Self {
        Self {
            active,
            epoch: None,
            started: None,
        }
    }

    pub(crate) fn native(terminal: &libghostty_vt::Terminal<'_, '_>) -> Result<Self> {
        let hold = terminal.render_hold();
        Ok(Self {
            active: terminal.mode(libghostty_vt::mode::Mode::SYNC_OUTPUT)?,
            epoch: Some(hold.epoch),
            started: hold.started,
        })
    }
}

#[derive(Default)]
pub(crate) struct SynchronizedOutput {
    state: SynchronizedOutputState,
    identity: Option<SourceIdentity>,
    bound: bool,
    epoch: Option<u64>,
    observed_active: bool,
    released: bool,
}

impl SynchronizedOutput {
    /// Matches pinned Ghostty's synchronized-output mode-reset timer.
    pub(crate) const TIMEOUT: Duration = Duration::from_secs(1);

    pub(crate) fn state(&self) -> SynchronizedOutputState {
        self.state
    }

    pub(crate) fn next_deadline(&self) -> Option<Instant> {
        self.state.deadline
    }

    pub(crate) fn same_source(&self, source: &Source<'_>) -> bool {
        self.bound && self.identity == source.cache_identity()
    }

    /// A release requires a fresh scene even if only terminal metadata changed.
    pub(crate) fn take_released(&mut self) -> bool {
        std::mem::take(&mut self.released)
    }

    /// Run before dimensions, image access, or delta capture. True retains pixels.
    /// The caller owns the deadline wake; this method never sleeps or waits.
    pub(crate) fn update(&mut self, source: &mut Source<'_>) -> Result<bool> {
        self.update_at(source, Instant::now())
    }

    fn update_at(&mut self, source: &mut Source<'_>, now: Instant) -> Result<bool> {
        let identity = source.cache_identity();
        let metadata = source.synchronized_output()?;
        if !self.bound || self.identity != identity {
            *self = Self {
                identity,
                bound: true,
                ..Self::default()
            };
        }
        let was_holding = self.state.deadline.is_some();
        let new_hold = metadata.active && (!self.observed_active || metadata.epoch != self.epoch);
        self.epoch = metadata.epoch;
        self.observed_active = metadata.active;
        if !metadata.active {
            self.state.active = false;
            self.state.deadline = None;
            self.released |= was_holding;
            return Ok(false);
        }
        if new_hold {
            self.state = SynchronizedOutputState {
                active: true,
                deadline: Some(metadata.started.unwrap_or(now) + Self::TIMEOUT),
                timed_out: false,
            };
        }
        if self.state.deadline.is_some_and(|deadline| now >= deadline) {
            self.state.deadline = None;
            self.state.timed_out = true;
            self.released = true;
        }
        if self.state.timed_out {
            // Detached frames cannot be changed. Keep this epoch released until
            // a false flag or a different live native epoch starts another hold.
            source.release_synchronized_output()?;
            self.state.active = false;
            return Ok(false);
        }
        Ok(self.state.deadline.is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Frame, Session, SessionOptions};

    fn session() -> Result<Session> {
        let mut session = Session::replay(SessionOptions {
            columns: 3,
            rows: 1,
            cell_width: 8,
            cell_height: 16,
            shell_integration: false,
            ..Default::default()
        })?;
        session.feed(b"\x1b[?25l\x1b[41m  ")?;
        Ok(session)
    }

    #[test]
    fn sync_native_sequences_capture_during_hold_and_release_on_resize() -> Result<()> {
        let mut session = session()?;
        let mut sync = SynchronizedOutput::default();
        assert!(!sync.update(&mut Source::Session(&mut session))?);
        let previous_background = session.frame()?.lines[0].cells[0].bg;
        session.feed(b"\x1b[?2026h\r\x1b[42m  ")?;
        let started = session.render_sync_metadata()?.started.unwrap();
        assert!(sync.update(&mut Source::Session(&mut session))?);
        assert_eq!(
            sync.next_deadline(),
            Some(started + SynchronizedOutput::TIMEOUT)
        );
        // The real native capture exposes new cells during the hold. It does
        // not buffer VT output; the presentation controller must retain pixels.
        let frame = session.frame()?;
        assert!(frame.synchronized_output);
        assert_ne!(frame.lines[0].cells[0].bg, previous_background);
        session.feed(b"\x1b[?2026h")?;
        assert_eq!(session.render_sync_metadata()?.started, Some(started));
        session.feed(b"\x1b[?2026l\x1b[?2026h")?;
        assert!(sync.update(&mut Source::Session(&mut session))?);
        assert!(session.render_sync_metadata()?.started.unwrap() >= started);
        session.resize(4, 1, 8, 16)?;
        assert!(!sync.update(&mut Source::Session(&mut session))?);
        assert!(sync.take_released());
        assert!(!session.frame()?.synchronized_output);
        Ok(())
    }

    #[test]
    fn sync_fail_safe_resets_native_mode_and_observer_without_waiting() -> Result<()> {
        let mut session = session()?;
        let mut view = session.view()?;
        session.feed(b"\x1b[?2026h\r\x1b[42m  ")?;
        let mut sync = SynchronizedOutput::default();
        let now = Instant::now();
        assert!(sync.update_at(&mut Source::Session(&mut session), now)?);
        let due = sync.next_deadline().unwrap();
        assert!(!sync.update_at(&mut Source::Session(&mut session), due)?);
        assert!(sync.state().timed_out);
        assert!(!sync.state().active);
        assert!(!session.frame()?.synchronized_output);
        assert!(sync.take_released());
        assert!(!sync.take_released());
        // An observer owns a different native terminal. Release it without
        // touching the source or requiring a fresh output chunk.
        let mut observer_sync = SynchronizedOutput::default();
        assert!(observer_sync.update_at(&mut Source::View(&mut view), now)?);
        let due = observer_sync.next_deadline().unwrap();
        assert!(!observer_sync.update_at(&mut Source::View(&mut view), due)?);
        assert!(!view.frame()?.synchronized_output);
        session.feed(b"\x1b[?2026h")?;
        assert!(sync.update(&mut Source::Session(&mut session))?);
        session.feed(b"\x1bc")?;
        assert!(!sync.update(&mut Source::Session(&mut session))?);
        assert!(sync.take_released());
        // A first render after the native deadline must release immediately,
        // rather than starting a fresh timeout at the first observation.
        session.feed(b"\x1b[?2026h")?;
        let started = session.render_sync_metadata()?.started.unwrap();
        let mut late = SynchronizedOutput::default();
        assert!(!late.update_at(
            &mut Source::Session(&mut session),
            started + SynchronizedOutput::TIMEOUT
        )?);
        assert!(late.state().timed_out);
        assert!(!session.frame()?.synchronized_output);
        Ok(())
    }

    #[test]
    fn sync_detached_frames_have_fixed_deadlines_and_new_hold_edges() -> Result<()> {
        let mut frame = Frame {
            synchronized_output: true,
            ..Default::default()
        };
        let now = Instant::now();
        let mut sync = SynchronizedOutput::default();
        assert!(sync.update_at(&mut Source::Frame(&frame), now)?);
        let due = sync.next_deadline().unwrap();
        assert!(sync.update_at(&mut Source::Frame(&frame), due - Duration::from_nanos(1))?);
        assert_eq!(sync.next_deadline(), Some(due));
        assert!(!sync.update_at(&mut Source::Frame(&frame), due)?);
        assert!(!sync.update_at(
            &mut Source::Frame(&frame),
            due + SynchronizedOutput::TIMEOUT
        )?);
        frame.synchronized_output = false;
        assert!(!sync.update_at(&mut Source::Frame(&frame), due)?);
        frame.synchronized_output = true;
        assert!(sync.update_at(&mut Source::Frame(&frame), due)?);
        assert!(!sync.state().timed_out);
        Ok(())
    }

    #[cfg(feature = "render-cpu")]
    #[test]
    fn sync_cpu_retains_pixels_first_frame_and_native_resize_release() -> Result<()> {
        let mut session = session()?;
        let options = super::super::RenderOptions {
            show_cursor: false,
            padding: 2,
            ..Default::default()
        };
        let renderer = crate::headless::Renderer::new(options.clone())?;
        let mut target = renderer.target();
        let baseline = target.render_session(&mut session)?.rgba().to_vec();
        session.feed(b"\x1b[?2026h\r\x1b[42m  ")?;
        assert_eq!(target.render_session(&mut session)?.rgba(), baseline);
        assert!(target.next_deadline().is_some());
        let mut first = renderer.target();
        let background = session.frame()?.background;
        let blank_pixel = [
            (background >> 16) as u8,
            (background >> 8) as u8,
            background as u8,
            255,
        ];
        let blank = first.render_session(&mut session)?;
        assert_eq!((blank.width(), blank.height()), options.dimensions(3, 1)?);
        assert!(
            blank
                .rgba()
                .chunks_exact(4)
                .all(|pixel| pixel == blank_pixel)
        );
        session.feed(b"\x1b[?2026l")?;
        let released = target.render_session(&mut session)?.rgba().to_vec();
        assert_ne!(released, baseline);
        assert_eq!(released, first.render_session(&mut session)?.rgba());
        session.feed(b"\x1b[?2026h\r\x1b[44m  ")?;
        assert_eq!(target.render_session(&mut session)?.rgba(), released);
        session.resize(4, 1, 8, 16)?;
        let resized = target.render_session(&mut session)?;
        assert_eq!(
            (resized.width(), resized.height()),
            options.dimensions(4, 1)?
        );
        assert_eq!(
            resized.rgba(),
            renderer.render_session(&mut session)?.rgba()
        );
        let mut other = self::session()?;
        other.feed(b"\x1b[?2026h\r\x1b[42m  ")?;
        let background = other.frame()?.background;
        let blank_pixel = [
            (background >> 16) as u8,
            (background >> 8) as u8,
            background as u8,
            255,
        ];
        let switched = target.render_session(&mut other)?;
        assert_eq!(
            (switched.width(), switched.height()),
            options.dimensions(3, 1)?
        );
        assert!(
            switched
                .rgba()
                .chunks_exact(4)
                .all(|pixel| pixel == blank_pixel)
        );
        other.feed(b"\x1b[?2026l")?;
        assert_eq!(
            target.render_session(&mut other)?.rgba(),
            renderer.render_session(&mut other)?.rgba()
        );
        Ok(())
    }

    #[cfg(feature = "render-gpu")]
    #[test]
    #[ignore = "requires a physical Vulkan GPU"]
    fn sync_gpu_retains_external_target_first_frame_and_forced_release() -> Result<()> {
        use crate::wgpu_renderer::{GpuResources, Readback};
        let (device, queue) = crate::wgpu_renderer::tests::native_device()?;
        let mut session = session()?;
        let options = super::super::RenderOptions {
            show_cursor: false,
            padding: 2,
            ..Default::default()
        };
        let resources = GpuResources::new(&device, &queue);
        let mut renderer = resources.renderer(options.clone())?;
        renderer.render(&mut session)?;
        let (width, height) = options.dimensions(3, 1)?;
        let mut readback = Readback::new(&device, width, height)?;
        let baseline = readback.read(&device, &queue, renderer.native_texture())?;
        session.feed(b"\x1b[?2026h\r\x1b[42m  ")?;
        renderer.render(&mut session)?;
        assert_eq!(
            readback.read(&device, &queue, renderer.native_texture())?,
            baseline
        );
        assert!(renderer.next_deadline().is_some());
        // A replacement target must receive the retained scene, not held cells.
        renderer.set_target(device.create_texture(&wgpu::TextureDescriptor {
            label: Some("synchronized-output retained external target"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            texture_binding_view_dimension: None,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        }))?;
        renderer.render(&mut session)?;
        assert_eq!(
            readback.read(&device, &queue, renderer.native_texture())?,
            baseline
        );
        let mut first = resources.renderer(options.clone())?;
        first.render(&mut session)?;
        assert_eq!(
            (
                first.native_texture().width(),
                first.native_texture().height()
            ),
            (width, height)
        );
        let background = session.frame()?.background;
        let blank_pixel = [
            (background >> 16) as u8,
            (background >> 8) as u8,
            background as u8,
            255,
        ];
        assert!(
            readback
                .read(&device, &queue, first.native_texture())?
                .chunks_exact(4)
                .all(|pixel| pixel == blank_pixel)
        );
        let mut deadline = SynchronizedOutput::default();
        assert!(deadline.update(&mut Source::Session(&mut session))?);
        let due = deadline.next_deadline().unwrap();
        assert!(!deadline.update_at(&mut Source::Session(&mut session), due)?);
        assert!(!session.frame()?.synchronized_output);
        renderer.render(&mut session)?;
        let released = readback.read(&device, &queue, renderer.native_texture())?;
        assert_ne!(released, baseline);
        first.render(&mut session)?;
        assert_eq!(
            readback.read(&device, &queue, first.native_texture())?,
            released
        );
        // Native resize ends a new hold and internal targets follow the new grid.
        session.feed(b"\x1b[?2026h\r\x1b[44m  ")?;
        first.render(&mut session)?;
        session.resize(4, 1, 8, 16)?;
        first.render(&mut session)?;
        assert_eq!(
            (
                first.native_texture().width(),
                first.native_texture().height()
            ),
            options.dimensions(4, 1)?
        );
        assert!(!first.synchronized_output().active);
        Ok(())
    }
}
