//! Optional retained mask of terminal glyph alpha, for host graphics.
use super::GpuRenderer;
use super::drawing::RECTANGLE_VERTICES;
use super::resources::{pipeline, pipeline_entry};

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R8Unorm;

pub(super) struct Mask {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
}

impl Mask {
    fn new(device: &wgpu::Device, size: wgpu::Extent3d) -> Self {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("terminal glyph coverage"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            texture_binding_view_dimension: None,
            format: FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        Self { texture, view }
    }
}

#[derive(Default)]
pub(super) enum GlyphCoverage {
    #[default]
    Off,
    /// The next drawing must cover every row. It can reuse this allocation.
    Pending(Option<Mask>),
    Ready(Mask),
}

impl GlyphCoverage {
    pub(super) fn enabled(&self) -> bool {
        !matches!(self, Self::Off)
    }

    pub(super) fn pending(&self) -> bool {
        matches!(self, Self::Pending(_))
    }

    fn mask(&self) -> Option<&Mask> {
        match self {
            Self::Off => None,
            Self::Pending(mask) => mask.as_ref(),
            Self::Ready(mask) => Some(mask),
        }
    }

    pub(super) fn texture_bytes(&self) -> u64 {
        self.mask().map_or(0, |mask| {
            u64::from(mask.texture.width()) * u64::from(mask.texture.height())
        })
    }

    /// Redraw every row next time. Submitted mask pixels stay intact until then.
    pub(super) fn invalidate(&mut self) {
        *self = match std::mem::take(self) {
            Self::Ready(mask) => Self::Pending(Some(mask)),
            other => other,
        };
    }

    /// Use a new texture next time, without destroying one a host can still sample.
    pub(super) fn detach(&mut self) {
        if self.enabled() {
            *self = Self::Pending(None);
        }
    }

    /// Free the texture now. Dropping a browser texture only frees it at collection.
    pub(super) fn evict(&mut self) {
        if let Some(mask) = self.mask() {
            mask.texture.destroy();
        }
        self.detach();
    }

    pub(super) fn set_enabled(&mut self, enabled: bool) {
        if enabled == self.enabled() {
            return;
        }
        self.evict();
        *self = if enabled {
            Self::Pending(None)
        } else {
            Self::Off
        };
    }
}

/// Created on first use and shared by every renderer in the pool.
pub(super) struct CoveragePipelines {
    clear: wgpu::RenderPipeline,
    rectangles: wgpu::RenderPipeline,
}

impl CoveragePipelines {
    fn new(device: &wgpu::Device) -> Self {
        Self {
            clear: pipeline(
                device,
                include_str!("shaders/coverage_clear.wgsl"),
                FORMAT,
                None,
                false,
            ),
            rectangles: pipeline_entry(
                device,
                include_str!("shaders/rectangles.wgsl"),
                FORMAT,
                Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                true,
                "fs_coverage",
            ),
        }
    }
}

impl GpuRenderer {
    /// Keep an `R8Unorm` mask of the alpha that terminal glyphs paint, including
    /// color, box-drawing and block glyphs. Backgrounds, cursors, underlines and
    /// other decorations, images, host layers and postprocessing are excluded.
    ///
    /// Enabling redraws every row on the next update that is not held by
    /// synchronized output. Later updates redraw only changed rows. The setting
    /// survives eviction, reconfiguration and recovery. Disabling destroys the
    /// texture immediately, so submit commands that sample it first.
    pub fn set_glyph_coverage(&mut self, enabled: bool) {
        self.coverage.set_enabled(enabled);
    }

    /// The mask that matches the last encoded grid, at the exact output size.
    ///
    /// It has `TEXTURE_BINDING` usage. It is absent until a complete update, and
    /// again after [`Self::invalidate`], a target change, or eviction. Its contents
    /// change when the encoder of an update is submitted. The texture object can
    /// change with any update. A replaced texture is not destroyed here.
    pub fn glyph_coverage(&self) -> Option<&wgpu::Texture> {
        match &self.coverage {
            GlyphCoverage::Ready(mask) => Some(&mask.texture),
            _ => None,
        }
    }

    /// Redraw dirty rows from the geometry that this update already prepared.
    /// Each row's glyph rectangles precede its decorations, from `first_glyph`.
    pub(super) fn encode_glyph_coverage(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        full: bool,
        first_glyph: u32,
    ) {
        let mask = match std::mem::take(&mut self.coverage) {
            GlyphCoverage::Off => return,
            GlyphCoverage::Ready(mask) | GlyphCoverage::Pending(Some(mask)) => mask,
            GlyphCoverage::Pending(None) => Mask::new(&self.device, self.texture.size()),
        };
        {
            let shared = self.resources.0.borrow();
            let group = self.text_group.borrow();
            let pipelines = shared
                .coverage
                .get_or_init(|| CoveragePipelines::new(&self.device));
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("terminal glyph coverage"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &mask.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: if full {
                            wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT)
                        } else {
                            wgpu::LoadOp::Load
                        },
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            if !full {
                pass.set_pipeline(&pipelines.clear);
                self.draw_dirty_rows(&mut pass);
                pass.set_scissor_rect(0, 0, self.texture.width(), self.texture.height());
            }
            pass.set_pipeline(&pipelines.rectangles);
            pass.set_vertex_buffer(0, self.vertex_buffer.slice(..));
            let mut start = first_glyph;
            for &y in &self.scene.dirty {
                let row = &self.scene.rows[y];
                let end = start + row.glyphs.len() as u32 * RECTANGLE_VERTICES;
                if start < end {
                    pass.draw(start..end, 0..1);
                }
                start = end + row.decorations.len() as u32 * RECTANGLE_VERTICES;
            }
            // The cursor's own glyph is always the last prepared text area.
            let cursor_text = self
                .scene
                .dirty
                .iter()
                .any(|&y| self.scene.rows[y].cursor_text.is_some());
            self.text_renderer.render_coverage(
                &self.device,
                &group.atlas,
                &self.viewport,
                &mut pass,
                cursor_text,
            );
        }
        self.coverage = GlyphCoverage::Ready(mask);
    }
}

#[cfg(test)]
mod tests {
    use crate::wgpu_renderer::{
        GpuRenderer, GpuResources, Readback, RenderOptions, Result,
        resources::{FORMAT, pipeline_entry},
        tests::{native_device, target},
    };
    use crate::{Session, SessionOptions};

    /// Sample the mask as a host does, because it has no copy usage.
    fn mask(renderer: &GpuRenderer) -> Result<Vec<u8>> {
        let (device, queue) = (renderer.device(), renderer.queue());
        let mask = renderer
            .glyph_coverage()
            .expect("a complete update has a mask");
        let (width, height) = (mask.width(), mask.height());
        let copy = target(
            device,
            width,
            height,
            FORMAT,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        );
        let pipeline = pipeline_entry(
            device,
            include_str!("shaders/layer.wgsl"),
            FORMAT,
            None,
            false,
            "fs_srgb",
        );
        let binding = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(
                    &mask.create_view(&Default::default()),
                ),
            }],
        });
        let view = copy.create_view(&Default::default());
        let mut encoder = device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: Default::default(),
                })],
                ..Default::default()
            });
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &binding, &[]);
            pass.draw(0..3, 0..1);
        }
        queue.submit([encoder.finish()]);
        let pixels = Readback::new(device, width, height)?.read(device, queue, &copy)?;
        Ok(pixels.chunks_exact(4).map(|pixel| pixel[0]).collect())
    }

    fn destroyed(device: &wgpu::Device, texture: &wgpu::Texture) -> bool {
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let _view = texture.create_view(&Default::default());
        pollster::block_on(scope.pop()).is_some()
    }

    fn session(input: &str) -> Result<Session> {
        let mut session = Session::replay(SessionOptions {
            columns: 6,
            rows: 3,
            shell_integration: false,
            ..Default::default()
        })?;
        session.feed(input.as_bytes())?;
        Ok(session)
    }

    #[test]
    fn hardware_glyphs_cover_thick_decorations_from_the_row_above() -> Result<()> {
        let (device, queue) = native_device()?;
        let resources = GpuResources::new(&device, &queue);
        let options = RenderOptions {
            font_size: 64.0,
            cell_width: 8,
            cell_height: 2,
            baseline: 2.0,
            padding: 0,
            show_cursor: false,
            ..Default::default()
        };
        let (width, height) = options.dimensions(6, 3)?;
        let mut readback = Readback::new(&device, width, height)?;
        let mut render = |input: &str| -> Result<(Vec<u8>, Vec<u8>)> {
            let mut renderer = resources.renderer(options.clone())?;
            renderer.set_glyph_coverage(true);
            renderer.render(&mut session(input)?)?;
            let pixels = readback.read(&device, &queue, renderer.native_texture())?;
            Ok((pixels, mask(&renderer)?))
        };
        let (plain, plain_mask) = render("  \r\n\x1b[32m█")?;
        let (lined, lined_mask) = render("\x1b[31;53m  \x1b[0m\r\n\x1b[32m█")?;
        // The first two cells of the second row: a block glyph, then a blank.
        let cell = |pixels: &[u8], column: usize| {
            let start = (2 * width as usize + column * 8) * 4;
            pixels[start..start + 8 * 4].to_vec()
        };
        assert_ne!(cell(&lined, 1), cell(&plain, 1), "the overline must spill");
        assert_eq!(cell(&lined, 0), cell(&plain, 0));
        assert_eq!(lined_mask, plain_mask);
        Ok(())
    }

    #[test]
    fn hardware_mask_keeps_only_glyphs_across_partial_held_and_rebuilt_frames() -> Result<()> {
        let (device, queue) = native_device()?;
        let resources = GpuResources::new(&device, &queue);
        let options = RenderOptions {
            cell_width: 10,
            cell_height: 22,
            padding: 3,
            ..Default::default()
        };
        let mut styled = session("\x1b[4;9mA\x1b[0m\r\n█\r\n\x1b[44m ")?;
        let mut plain = session("\x1b[?25lA\r\n█")?;
        let mut renderer = resources.renderer(options.clone())?;
        renderer.render(&mut styled)?;
        let (width, height) = options.dimensions(6, 3)?;
        let mut readback = Readback::new(&device, width, height)?;
        let output = readback.read(&device, &queue, renderer.native_texture())?;
        let revision = renderer.output_revision();
        let bytes = renderer.memory_usage().texture_bytes;

        // An idle terminal redraws once, without changing its own pixels.
        renderer.set_glyph_coverage(true);
        assert!(renderer.glyph_coverage().is_none());
        renderer.render(&mut styled)?;
        assert!(renderer.output_revision() > revision);
        assert_eq!(
            readback.read(&device, &queue, renderer.native_texture())?,
            output
        );
        assert_eq!(
            renderer.memory_usage().texture_bytes,
            bytes + u64::from(width) * u64::from(height)
        );
        let first = mask(&renderer)?;
        let mut undecorated = resources.renderer(options.clone())?;
        undecorated.set_glyph_coverage(true);
        undecorated.set_track_font_text(true);
        undecorated.render(&mut plain)?;
        assert_eq!(first, mask(&undecorated)?);
        assert_eq!(
            undecorated.rendered_text(true),
            [0, 1, u32::from('A'), 1, 0, 2, 0]
        );
        undecorated.set_track_font_text(false);
        assert!(undecorated.rendered_text(true).is_empty());
        assert!(
            undecorated
                .scene
                .rows
                .iter()
                .all(|row| row.font_text.is_none())
        );
        let row = |mask: &[u8], y: u32| {
            let start = ((options.padding + y * options.cell_height) * width) as usize;
            mask[start..start + (options.cell_height * width) as usize].to_vec()
        };
        assert!(row(&first, 0).iter().any(|&alpha| alpha != 0));
        for line in row(&first, 1).chunks_exact(width as usize) {
            assert!(line[3..13].iter().all(|&alpha| alpha == 255));
            assert!(line[13..].iter().all(|&alpha| alpha == 0));
        }
        assert!(row(&first, 2).iter().all(|&alpha| alpha == 0));

        // Changed and erased rows replace their old glyphs.
        styled.feed(b"\x1b[2;1H\x1b[0m\x1b[Kb")?;
        renderer.render(&mut styled)?;
        assert!(renderer.scene.dirty.len() < 3, "other rows stay retained");
        let partial = mask(&renderer)?;
        assert_ne!(partial, first);
        let mut fresh = resources.renderer(options.clone())?;
        fresh.render(&mut styled)?;
        let output = readback.read(&device, &queue, fresh.native_texture())?;

        // Interest during a hold keeps the output until the hold ends.
        styled.feed(b"\x1b[?2026h")?;
        fresh.set_glyph_coverage(true);
        fresh.render(&mut styled)?;
        assert!(fresh.glyph_coverage().is_none());
        assert_eq!(
            readback.read(&device, &queue, fresh.native_texture())?,
            output
        );
        styled.feed(b"\x1b[?2026l")?;
        fresh.render(&mut styled)?;
        assert_eq!(mask(&fresh)?, partial);

        // The setting outlives its texture.
        renderer.reconfigure(options, None)?;
        assert!(renderer.glyph_coverage().is_none());
        renderer.render(&mut styled)?;
        assert_eq!(mask(&renderer)?, partial);
        let evicted = renderer.glyph_coverage().unwrap().clone();
        renderer.evict_targets()?;
        assert!(renderer.glyph_coverage().is_none());
        assert!(destroyed(&device, &evicted));
        renderer.render(&mut styled)?;
        assert_eq!(mask(&renderer)?, partial);
        let released = renderer.glyph_coverage().unwrap().clone();
        assert!(!destroyed(&device, &released));
        renderer.set_glyph_coverage(false);
        assert!(renderer.glyph_coverage().is_none());
        assert!(destroyed(&device, &released));
        assert_eq!(renderer.memory_usage().texture_bytes, bytes);
        Ok(())
    }
}
