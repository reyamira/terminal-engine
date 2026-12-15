use super::resources::validate_texture;
use super::{Error, ErrorKind, Result, gpu_error, invalid};

/// Reusable staging storage for explicit, blocking RGBA8/BGRA8 GPU readback.
///
/// Allocate this separately from rendering. Reads return tightly packed RGBA
/// bytes and wait only for the copy submission. The staging buffer is reused.
/// All handles passed to this object must belong to its original device.
pub struct Readback {
    buffer: wgpu::Buffer,
    width: u32,
    height: u32,
    stride: u32,
}

impl Readback {
    pub fn new(device: &wgpu::Device, width: u32, height: u32) -> Result<Self> {
        let stride = width
            .checked_mul(4)
            .and_then(|bytes| bytes.checked_add(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT - 1))
            .map(|bytes| {
                bytes / wgpu::COPY_BYTES_PER_ROW_ALIGNMENT * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT
            })
            .ok_or_else(|| {
                Error::new(ErrorKind::LimitExceeded, "GPU readback row size overflow")
            })?;
        let size = u64::from(stride) * u64::from(height);
        if width == 0
            || height == 0
            || width > device.limits().max_texture_dimension_2d
            || height > device.limits().max_texture_dimension_2d
            || size > device.limits().max_buffer_size
            || size > usize::MAX as u64
        {
            return Err(Error::new(
                ErrorKind::LimitExceeded,
                "GPU readback dimensions exceed device limits",
            ));
        }
        Ok(Self {
            buffer: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("terminal explicit readback"),
                size,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            }),
            width,
            height,
            stride,
        })
    }

    pub fn read(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        texture: &wgpu::Texture,
    ) -> Result<Vec<u8>> {
        let mut rgba = Vec::new();
        self.read_into(device, queue, texture, &mut rgba)?;
        Ok(rgba)
    }

    /// Reuse both staging storage and the caller's output allocation.
    pub fn read_into(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        texture: &wgpu::Texture,
        rgba: &mut Vec<u8>,
    ) -> Result<()> {
        validate_texture(
            texture,
            self.width,
            self.height,
            wgpu::TextureUsages::COPY_SRC,
        )?;
        let bgra = match texture.format() {
            wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Rgba8UnormSrgb => false,
            wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb => true,
            _ => return Err(invalid("GPU readback requires an RGBA8 or BGRA8 texture")),
        };
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("terminal explicit readback"),
        });
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &self.buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(self.stride),
                    rows_per_image: Some(self.height),
                },
            },
            texture.size(),
        );
        let submission = queue.submit([encoder.finish()]);
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        self.buffer
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                let _ = sender.send(result);
            });
        if let Err(error) = device.poll(wgpu::PollType::Wait {
            submission_index: Some(submission),
            timeout: None,
        }) {
            self.buffer.unmap();
            return Err(gpu_error(error));
        }
        if let Err(error) = receiver
            .recv()
            .map_err(gpu_error)
            .and_then(|result| result.map_err(gpu_error))
        {
            self.buffer.unmap();
            return Err(error);
        }
        let result = (|| {
            let mapped = self
                .buffer
                .slice(..)
                .get_mapped_range()
                .map_err(gpu_error)?;
            let size = self.width as usize * self.height as usize * 4;
            rgba.clear();
            rgba.try_reserve(size)?;
            for row in mapped.chunks_exact(self.stride as usize) {
                rgba.extend_from_slice(&row[..self.width as usize * 4]);
            }
            if bgra {
                for pixel in rgba.chunks_exact_mut(4) {
                    pixel.swap(0, 2);
                }
            }
            Ok(())
        })();
        self.buffer.unmap();
        result
    }
}
