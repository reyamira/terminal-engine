//! Probe-only batched readbacks. Transport never maps pixel buffers or waits.
use std::sync::mpsc::{Receiver, sync_channel};
use terminal_engine::dmabuf::Result;

pub struct Snapshot {
    buffer: wgpu::Buffer,
    width: u32,
    height: u32,
    stride: u32,
    result: Receiver<std::result::Result<(), wgpu::BufferAsyncError>>,
}
impl Snapshot {
    pub fn enqueue(device: &wgpu::Device, queue: &wgpu::Queue, texture: &wgpu::Texture) -> Self {
        let stride = (texture.width() * 4).div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
            * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("batched diagnostic snapshot"),
            size: u64::from(stride) * u64::from(texture.height()),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("diagnostic snapshot copy"),
        });
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(stride),
                    rows_per_image: Some(texture.height()),
                },
            },
            texture.size(),
        );
        queue.submit([encoder.finish()]);
        let (sender, result) = sync_channel(1);
        buffer
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                let _ = sender.send(result);
            });
        Self {
            buffer,
            width: texture.width(),
            height: texture.height(),
            stride,
            result,
        }
    }
    /// Call only after the diagnostic batch's device completion wait.
    pub fn pixels(self) -> Result<Vec<u8>> {
        self.result.try_recv()??;
        let mapped = self.buffer.slice(..).get_mapped_range()?;
        let row_bytes = self.width as usize * 4;
        let mut pixels = Vec::with_capacity(row_bytes * self.height as usize);
        for row in mapped.chunks_exact(self.stride as usize) {
            pixels.extend_from_slice(&row[..row_bytes]);
        }
        drop(mapped);
        self.buffer.unmap();
        Ok(pixels)
    }
}
