//! Glyphon -> exportable Vulkan allocation -> independent WGPU Vulkan compositor.
mod native;
mod sample;
mod vulkan;

use std::{path::Path, time::Instant};
use terminal_engine::{
    Session, SessionOptions,
    wgpu_renderer::{GpuResources, Readback, RenderOptions},
};
type Result<T, E = Box<dyn std::error::Error>> = std::result::Result<T, E>;

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let node = args.next().unwrap_or_else(|| "/dev/dri/renderD128".into());
    let columns: u32 = args.next().map_or(Ok(40), |v| v.parse())?;
    let rows: u32 = args.next().map_or(Ok(8), |v| v.parse())?;
    let iterations: u32 = args.next().map_or(Ok(4), |v| v.parse())?;
    if columns == 0 || rows == 0 || iterations < 2 || args.next().is_some() {
        return Err("usage: native-export [render-node [columns rows iterations]]; dimensions positive, iterations >= 2".into());
    }
    let (producer, producer_queue) = pollster::block_on(vulkan::device(Path::new(&node)))?;
    // Independent instance, logical device, queue, texture import, and composition pipeline.
    let (consumer, consumer_queue) = pollster::block_on(vulkan::device(Path::new(&node)))?;
    let options = RenderOptions::default();
    let (width, height) = options.dimensions(columns, rows)?;
    let mut session = Session::replay(SessionOptions {
        columns,
        rows,
        cell_width: options.cell_width,
        cell_height: options.cell_height,
        shell_integration: false,
        ..Default::default()
    })?;
    session.feed(b"\x1b[?25l\x1b[44;97mGLYPHON DMA-BUF EXPORT\x1b[0m\r\n\x1b[41m RED \x1b[42m GREEN \x1b[44m BLUE \x1b[0m\r\nUnicode: \xce\xbb \xe4\xb8\xad\r\n")?;
    let resources = GpuResources::new(&producer, &producer_queue);
    let mut renderer = resources.renderer(options)?;
    let present = producer.create_texture(&wgpu::TextureDescriptor {
        label: Some("glyphon BGRA export source"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Bgra8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let mut allocation = native::Allocation::new(&producer, width, height)?;
    let compositor = sample::Sample::new(&consumer, width, height);
    let mut readback = Readback::new(&producer, width, height)?;
    let mut previous = Vec::new();
    let start = Instant::now();
    for revision in 0..iterations {
        session.feed(
            format!(
                "\x1b[{rows};1H\x1b[4{};93mREVISION {revision:08}\x1b[0m",
                revision % 2 + 1
            )
            .as_bytes(),
        )?;
        renderer.render(&mut session)?;
        let mut encoder = producer.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("glyphon export format conversion"),
        });
        renderer.encode_present(&mut encoder, &present)?;
        producer_queue.submit([encoder.finish()]);
        let lease = allocation.publish(&producer_queue, &present)?;
        if lease.reusable() {
            return Err("leased native allocation allowed reuse".into());
        }
        let texture = lease.import(&consumer)?;
        vulkan::ownership_external(&consumer, &consumer_queue, &texture, true)?;
        compositor.submit(&consumer, &consumer_queue, &texture);
        let actual = compositor.readback(&consumer, &consumer_queue)?;
        // Independent diagnostic readback is not part of the export/compositor path.
        let mut reference = readback.read(&producer, &producer_queue, renderer.native_texture())?;
        for rgba in reference.chunks_exact_mut(4) {
            rgba.swap(0, 2);
        }
        if actual != reference {
            let mismatches = actual
                .iter()
                .zip(&reference)
                .filter(|(a, b)| a != b)
                .count();
            return Err(format!("native export pixel mismatch: channels={mismatches}").into());
        }
        if revision > 0 && actual == previous {
            return Err("exported revision did not change pixels".into());
        }
        if !actual
            .chunks_exact(4)
            .any(|pixel| pixel[0] != pixel[1] || pixel[1] != pixel[2])
        {
            return Err("glyphon output has no colored pixels".into());
        }
        previous = actual;
        lease.release(&consumer, &consumer_queue, texture)?;
        if !allocation.reusable() {
            return Err("consumer-complete allocation was not released".into());
        }
    }
    println!(
        "native_export pixels={width}x{height} revisions={iterations} equivalent=true mismatched_channels=0 changed_each_revision=true"
    );
    println!(
        "allocation_count=1 completed_leases={} storage_reuses={} busy_reuse_denied=true independent_logical_device=true",
        allocation.completed,
        allocation.completed - 1
    );
    println!(
        "sync=explicit_cpu_fence_wait producer_and_consumer=true sync_file_export=false implicit_sync_assumed=false"
    );
    println!(
        "path=glyphon_rgba_to_bgra_then_gpu_copy_to_linear_dmabuf ordinary_wgpu_texture_export=false elapsed_ms={:.3} diagnostics_included=true",
        start.elapsed().as_secs_f64() * 1000.0
    );
    Ok(())
}
