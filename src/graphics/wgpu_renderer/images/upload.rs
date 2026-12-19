use super::Image;
use crate::ImageResource;

impl Image {
    pub(super) fn upload(
        resource: &ImageResource<'_>,
        channels: usize,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        pipeline: &wgpu::RenderPipeline,
        sampler: &wgpu::Sampler,
        performance: &std::rc::Rc<super::super::performance::Performance>,
    ) -> Self {
        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("native Kitty resource"),
            size: wgpu::Extent3d {
                width: resource.width,
                height: resource.height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            texture_binding_view_dimension: None,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let binding = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("native Kitty resource binding"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(
                        &target.create_view(&Default::default()),
                    ),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(sampler),
                },
            ],
        });
        let mut image = Image {
            texture: target,
            opaque: false,
            binding,
        };
        image.write_pixels(resource, channels, queue, performance);
        image
    }

    pub(super) fn write_pixels(
        &mut self,
        resource: &ImageResource<'_>,
        channels: usize,
        queue: &wgpu::Queue,
        performance: &std::rc::Rc<super::super::performance::Performance>,
    ) {
        let _measurement = performance.start(super::super::performance::Stage::ImageUpload);
        let expanded;
        let pixels = if channels == 3 {
            expanded = resource
                .pixels
                .chunks_exact(3)
                .flat_map(|p| [p[0], p[1], p[2], 255])
                .collect::<Vec<_>>();
            &expanded[..]
        } else {
            resource.pixels
        };
        queue.write_texture(
            self.texture.as_image_copy(),
            pixels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(resource.width * 4),
                rows_per_image: Some(resource.height),
            },
            self.texture.size(),
        );
        self.opaque = channels == 3 || resource.pixels.chunks_exact(4).all(|p| p[3] == 255);
        performance.update(|stats| {
            stats.image_uploads += 1;
            stats.image_upload_bytes += u64::from(resource.width) * u64::from(resource.height) * 4;
        });
    }
}
