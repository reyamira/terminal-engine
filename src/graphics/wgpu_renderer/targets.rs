use super::resources::{FORMAT, PAINT_FORMAT, texture, validate_texture};
use super::{GpuRenderer, Result, invalid};
use crate::{Error, ErrorKind};

pub(super) const TARGET_USAGE: wgpu::TextureUsages = wgpu::TextureUsages::RENDER_ATTACHMENT
    .union(wgpu::TextureUsages::COPY_SRC)
    .union(wgpu::TextureUsages::COPY_DST)
    .union(wgpu::TextureUsages::TEXTURE_BINDING);

impl GpuRenderer {
    /// Bind an application-owned output texture without copying or reading it.
    ///
    /// The texture must be Rgba8Unorm, single-sample, two-dimensional, with
    /// RENDER_ATTACHMENT, TEXTURE_BINDING, COPY_SRC and COPY_DST usage. Its size
    /// must match the next source's dimensions including padding. A mismatch
    /// returns an error before rendering; this renderer never resizes this texture.
    /// Use [`Self::encode_present`] for BGRA or sRGB surface textures instead.
    pub fn set_target(&mut self, target: wgpu::Texture) -> Result<()> {
        if let Some(error) = self.device_loss() {
            return Err(error);
        }
        Self::check_dimensions(&self.device, target.width(), target.height())?;
        self.scene
            .options
            .check_pixels(target.width(), target.height())?;
        validate_texture(&target, target.width(), target.height(), TARGET_USAGE)?;
        if target.format() != FORMAT {
            return Err(invalid("native GPU target format must be Rgba8Unorm"));
        }
        self.replace_output(target, true);
        Ok(())
    }

    /// Return to an automatically resized, renderer-owned texture.
    pub fn use_internal_target(&mut self) -> Result<()> {
        if let Some(error) = self.device_loss() {
            return Err(error);
        }
        if !self.external_target {
            return Ok(());
        }
        let width = self.texture.width();
        let height = self.texture.height();
        self.replace_output(
            texture(&self.device, width, height, "terminal output", TARGET_USAGE),
            false,
        );
        Ok(())
    }

    /// Release renderer-owned frame textures and detach host layers.
    ///
    /// Submit previous commands first. Clones of renderer-owned targets and of the
    /// glyph coverage mask become invalid. On a healthy device, the internal target
    /// shrinks to one pixel. Do not present until the output revision advances.
    /// Reattach external targets and host layers if needed. A hold defers
    /// reconstruction.
    pub fn evict_targets(&mut self) -> Result<()> {
        self.resources.ensure_unbatched()?;
        // Replacing the output detaches the mask, so destroy it first.
        self.coverage.evict();
        if let Some(previous) = self.previous_output.take()
            && !self.previous_output_external
            && previous != self.texture
            && previous != self.paint_texture
        {
            previous.destroy();
        }
        let replace =
            self.external_target || self.texture.width() != 1 || self.texture.height() != 1;
        if replace {
            if !self.external_target {
                self.texture.destroy();
            }
            if self.paint_texture != self.texture {
                self.paint_texture.destroy();
            }
        }
        if replace && self.device_loss().is_none() {
            let target = texture(&self.device, 1, 1, "terminal output", TARGET_USAGE);
            self.install_output(target, false);
        } else {
            self.presentation_bindings.get_mut().clear();
        }
        self.layers.detach();
        self.effects.trim_caches();
        self.images.evict_snapshot();
        self.targets_evicted = true;
        self.invalidate();
        Ok(())
    }

    fn replace_output(&mut self, target: wgpu::Texture, external: bool) {
        // The source can enter synchronized output between the last draw and
        // this target switch. Keep that frame until we know whether to copy it.
        if !self.clear_target {
            self.previous_output = Some(self.texture.clone());
            self.previous_output_external = self.external_target;
        }
        self.install_output(target, external);
        self.scene.invalidate();
    }

    pub(super) fn install_output(&mut self, target: wgpu::Texture, external: bool) {
        self.texture = target;
        (self.paint_texture, self.view, self.paint_binding) = Self::paint_target(
            &self.device,
            &self.texture,
            external,
            self.scene.options.appearance.background_alpha(),
            &self.resources.0.borrow().resolve,
        );
        self.presentation_bindings.get_mut().clear();
        self.external_target = external;
        self.clear_target = true;
        self.coverage.detach();
    }
    pub(super) fn check_dimensions(device: &wgpu::Device, width: u32, height: u32) -> Result<()> {
        let limit = device.limits().max_texture_dimension_2d;
        if width == 0 || height == 0 || width > limit || height > limit {
            return Err(Error::new(
                ErrorKind::LimitExceeded,
                "terminal dimensions exceed the GPU texture limit",
            ));
        }
        Ok(())
    }

    pub(super) fn paint_target(
        device: &wgpu::Device,
        output: &wgpu::Texture,
        external: bool,
        alpha: u8,
        resolve: &wgpu::RenderPipeline,
    ) -> (wgpu::Texture, wgpu::TextureView, wgpu::BindGroup) {
        // Opaque output needs no alpha resolve and can paint through an sRGB view.
        let paint = if !external && alpha == 255 {
            output.clone()
        } else {
            texture(
                device,
                output.width(),
                output.height(),
                "terminal linear paint",
                TARGET_USAGE,
            )
        };
        let view = paint.create_view(&wgpu::TextureViewDescriptor {
            format: Some(PAINT_FORMAT),
            ..Default::default()
        });
        let binding = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("terminal alpha resolve"),
            layout: &resolve.get_bind_group_layout(0),
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&view),
            }],
        });
        (paint, view, binding)
    }

    pub(super) fn resolve_paint(&self, encoder: &mut wgpu::CommandEncoder) {
        if self.paint_texture == self.texture {
            return;
        }
        let output = self.texture.create_view(&Default::default());
        let shared = self.resources.0.borrow();
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("terminal alpha resolve"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &output,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        pass.set_pipeline(&shared.resolve);
        pass.set_bind_group(0, &self.paint_binding, &[]);
        pass.draw(0..3, 0..1);
    }
}
