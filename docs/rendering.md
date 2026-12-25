# Presentation, screenshots, and accessibility

Use `render-cpu` for screenshots without a GPU or display.
Use `render-gpu` with the application's WGPU device for portable presentation.
Use `native-offscreen` only on supported Linux native builds.
For embedding and owner loops, start with [sessions and views](embedding.md).

## Start with a headless screenshot

Run the [headless example](../examples/headless.rs) from a source checkout:

```sh
cargo run --release --locked --no-default-features --features render-cpu --example headless
```

Review the [rendering parity audit](rendering-parity.md) before replacing a native renderer.
Compilation checks do not prove physical GPU behavior.

## Accessibility and headless screenshots

With `accessibility`, use `accessibility::AccessibilitySnapshot::from_session`
or `from_view` to inspect the visible viewport. Navigate logical lines and
native prompt, command and output regions. Shell regions depend on OSC 133
markers, not guesses about prompt text. Refresh positions after a revision
change. Keep one `AccessKitTree` per observer. Forward its updates to the
host's platform adapter and translate selection requests with `selection_action`.
The host owns window focus and platform accessibility registration.

With `render-cpu`, reuse `headless::Renderer` across captures.
`render_session`, `render_view` and `render_frame` return an owned screenshot
with RGBA pixels and PNG export.
For repeated frames, keep one `renderer.target()` per view. A target retains
its pixels and shares font and glyph resources with the other targets.
Supply font files through `RenderOptions` for machines without system fonts.
Match the renderer and terminal cell sizes for image alignment. The example
writes `target/headless.png`. Screenshots and accessibility trees can reveal
sensitive terminal output.

The `png` feature decodes PNG input from the Kitty graphics protocol.
It does not control screenshot PNG export. `render-cpu` includes that export
without `png`. Enable `png` with `render-gpu` when terminal applications send
PNG images. The `gpu-terminal` example enables both features.

## Choosing a presentation path

`wgpu_renderer::GpuRenderer` is the portable renderer for an application-owned
WGPU device. The root `NativeGpuRenderer` is the native Ghostty EGL renderer,
available only with `native-offscreen`. They are separate rendering paths.
`Session::render_gpu`, `View::render_gpu` and `Scheduler::present_gpu` use the
native renderer, not portable WGPU.

With `render-cpu`, use `rendering::Renderer::new(policy, options)` for CPU
screenshots or native EGL. Add `native-offscreen` on Linux x86-64 GNU for EGL.
Without a supplied device, `Auto` tries native EGL before CPU.

Enable both `render-cpu` and `render-gpu` to use an application's WGPU device
with automatic CPU fallback. Supply one resource pool per device:

```rust,no_run
# #[cfg(all(feature = "render-cpu", feature = "render-gpu"))]
# fn capture(resources: &terminal_engine::wgpu_renderer::GpuResources,
#            view: &mut terminal_engine::View) -> terminal_engine::Result<()> {
use terminal_engine::rendering::{Renderer, RenderPolicy};
let mut renderer = Renderer::new_with_gpu(RenderPolicy::Auto, Default::default(), resources)?;
let pixels = renderer.render_rgba(view)?;
# Ok(())
# }
```

`Cpu` never uses the device. `Gpu` returns errors instead of switching to CPU.
With `Auto`, inspect `fallback_reason()` after a failed GPU initialization or
device loss. Call `rebind_gpu` with fresh resources to resume GPU rendering.
Query `gpu_backend()` to distinguish portable WGPU from native EGL.

`GpuResources::new` leaves the application's device-loss callback intact.
If the application already handles device loss, capture `resources.device_loss_notifier()`
and call `notifier.notify(reason, message)` in that callback. Otherwise, call
`resources.install_device_lost_callback()` once per device. Keep driving WGPU
events so the callback runs.

Keep one renderer per active view. Query `cell_size()` before creating a session.
CPU and WGPU share geometry; native EGL can use different font metrics.
`render_rgba` and `render_png` accept a mutable session or view.
`render_texture` leases a native EGL texture. `render_portable_texture` gives
access to the WGPU texture and `encode_present` without reading pixels back.
If the device fails, a texture request returns an error. Use a pixel request
for CPU fallback or bind a new device.

With `render-gpu`, the application owns adapter selection, presentation and
device recovery. This path does not require `native-offscreen` or `render-cpu`.
Use the `wgpu_renderer::wgpu` re-export for version-compatible types. Create
one `GpuResources` per device and one renderer per independently updated view.
The engine does not request a second device or read pixels back for display.

For a new terminal device, pass `&GpuResources::recommended_device_descriptor()`
to `adapter.request_device`. This selects WGPU's `MemoryHints::MemoryUsage`
instead of reserving larger blocks for throughput. If the application already
has a device, reuse it. Constructing `GpuResources` cannot change its allocator.
Share the pool across views with matching font and cell settings to reuse the
glyph atlas. Each view still needs its own output texture.

To match a native renderer, use its `metrics()` for cell dimensions and
`baseline()` for the distance from the cell top in physical pixels.
Read these again after changing fonts or DPI.

```rust,no_run
# #[cfg(feature = "render-gpu")]
# fn draw(device: &terminal_engine::wgpu_renderer::wgpu::Device,
#         queue: &terminal_engine::wgpu_renderer::wgpu::Queue,
#         view: &mut terminal_engine::View) -> terminal_engine::Result<()> {
use terminal_engine::wgpu_renderer::{GpuResources, RenderOptions};
let resources = GpuResources::new(device, queue);
let mut renderer = resources.renderer(RenderOptions::default())?;
renderer.render(view)?;
let texture = renderer.native_texture();
# Ok(())
# }
```

For an application-owned target, use `set_target` with a matching texture.
Use `encode_present` to copy the rendered content to a presentation texture.
Use `Readback` only when the host needs pixels in CPU memory.

## Multiple views and retained presentation

Prefer `Scheduler` when the engine can own the terminals. Keep one
`PresentationSchedule` per renderer and session. After `service`, check
`presentation_ready` and use `present` or `present_gpu`. Unchanged frames do
not schedule another turn. Use `wait_for_presentation` or arm the external
event loop with `presentation_deadline`. Invalidate after surface changes.
Use `SessionService` when another component must own the collection.

Use `GpuBatch::new(&resources)` for views on one resource pool. Call `encode`
for native output or `render` for a full presentation. Call `submit` once.
Dropping a batch discards its commands and forces fresh draws next time.
Do not interleave other updates on the same pool while a batch is open.

For split panes, call `GpuBatch::render_at` with a `PresentationRect` in physical
pixels. The engine places the source at the rectangle's top left without scaling.
It clips larger grids and fills uncovered pixels when a grid is smaller.
It also clips the rectangle to the target. Empty or off-target rectangles do nothing.
Pixels outside the rectangle stay unchanged.
This lets a remote viewer display a host grid without changing the host's size.
The host should show the remote grid size and indicate when the viewport clips it.

Use `GpuBatch::clear` for each acquired swapchain image, then render its panes.
Use `fill_rect` for host decorations in margins outside terminal content.
Keep focus marks outside cell rows so they cannot hide text.
Set each renderer's focus to `pane_focused && window_focused`.
Query renderer deadlines after submitting the batch.

```rust,no_run
# #[cfg(feature = "render-gpu")]
# fn draw(resources: &terminal_engine::wgpu_renderer::GpuResources,
#         renderer: &mut terminal_engine::wgpu_renderer::GpuRenderer,
#         view: &mut terminal_engine::View,
#         surface: &terminal_engine::wgpu_renderer::wgpu::Texture) -> terminal_engine::Result<()> {
use terminal_engine::wgpu_renderer::{GpuBatch, PresentationRect};
let mut batch = GpuBatch::new(resources)?;
batch.clear(surface, [0, 0, 0, 255])?;
batch.render_at(renderer, view, surface,
    PresentationRect { x: 8, y: 32, width: 640, height: 400 },
    [0, 0, 0, 255])?;
batch.submit()?;
# Ok(())
# }
```

Outside a batch, use `GpuRenderer::encode_present_at` with the same arguments.
Positioned targets require `RENDER_ATTACHMENT` and single-sample 2D RGBA8 or BGRA8,
with either Unorm or sRGB encoding. All handles must belong to the same device.
Fill colors use straight-alpha sRGB bytes. The engine premultiplies their code values.
Presentation replaces pixels; it does not blend terminal content over the target.
For sRGB attachments, the engine applies the exact sRGB transfer function first.
This preserves native terminal bytes, including translucent pixels.
Stable placements reuse their uniform buffer. Changed placements retain immutable
parameters, so multiple presentations in one encoder cannot overwrite earlier draws.

For a compositor texture that preserves its contents, keep one `PresentationTarget`
per texture and call `GpuBatch::render_damage`. The engine combines adjacent
changed rows. It copies RGBA8 regions or draws with a scissor for conversion.
Invalidate the target after another writer changes it. Use full presentation
for swapchain images with unknown contents. Outside a batch, commit the receipt
from `encode_present_damage` only after submitting its encoder.

`ManagedRenderer` takes a resource pool and a retained-byte budget. Register
each view with `insert`, then use `set_visibility` when a tab or window changes.
Keep feeding every session. Pass `(ManagedViewId, Source)` pairs to `render`.
Only focused and unfocused visible views draw. Background, hidden, minimized
and suspended views catch up on their next visible update.

The manager evicts the least recently used inactive views first. It keeps
visible output even when that exceeds the budget. Check `ManagedFrame::pressure`
for the excess. The estimate includes shared atlases, owned textures, buffers
and selected CPU caches, not driver residency or application-owned targets.
Use a separate pool to isolate a manager's budget.
Managers sharing a pool count each other's managed allocations. Each manager
can evict only its own views. Call `reclaim()` on each manager when pressure
changes, or `evict_inactive()` to drop all of its inactive view allocations.

Forward host memory notifications with `set_memory_pressure` on the scheduler
and manager. Elevated pressure halves the budget. Critical pressure quarters
it and evicts inactive views. Restore normal pressure when the host recovers.
After device loss, create a replacement `GpuResources` pool and await
`recover(&resources)`. Rebind external targets and supply visible sources again.

If the renderer cannot stay borrowed across an `await`, call `rebind(&resources)`.
Then prepare its shader chain again as described below.

Use `set_host_layers(below, above)` to composite application textures under and over
the terminal, before postprocessing. The textures must match the output size and use
`Rgba8Unorm` with an `Rgba8UnormSrgb` view. The renderer retains them. Call
`host_layers_changed()` after drawing into them again, and replace them after a resize.

`set_postprocess_shaders` waits while it borrows the renderer. To continue drawing,
await `prepare_postprocess_shaders(&shaders)?` separately, then call `install_postprocess`.

Use `GpuResources::renderer_with_fonts` to supply font files as bytes. `CellMetrics::measure`
gives the matching cell size and baseline. `font_families` lists the names in a file.
`reconfigure(options, fonts)` changes fonts, sizes or colors and keeps effects and layers.
The [browser SDK](client-interfaces.md#draw-with-webgpu) uses this renderer through WebGPU.

Both portable renderers use `RenderOptions.typography`. For example,
`options.typography.features = vec![(*b"ss01", 1)]` selects a stylistic set.
Use `ShapingBoundary::Cell` to prevent ligatures across cell boundaries.
Face overrides, fallback order, weights, thickening and emoji preferences
depend on the available fonts. Set `cell_width`, `cell_height` and `baseline`
on the render options and `offset_x` on the typography settings.

See the [rendering parity audit](https://github.com/reyamira/terminal-engine/blob/main/docs/rendering-parity.md) before replacing
the native renderer.

## Opt-in WGPU pipeline measurements

Call `renderer.set_performance_tracking(true)` to enable per-renderer CPU measurements.
Tracking is disabled by default. Disabled tracking does not read a clock,
request GPU timestamps, or wait for GPU completion.
Read cumulative values with `performance_stats()`. Use `take_performance_stats()`
to read and reset them. Both return `None` while tracking is disabled.
Changing the tracking setting clears the measurements.

`PipelinePerformanceStats` separates three CPU intervals:

- `image_upload_cpu`: source texture allocation, RGB expansion, queue writes,
  and binding creation. It excludes protocol processing, image decoding,
  resource validation, content hashing, and GPU transfer completion.
- `composition_cpu`: scene preparation, glyph work, and terminal command encoding
  after image update. It excludes source image uploads and presentation encoding.
- `presentation_encode_cpu`: presentation validation, resource preparation,
  and copy or draw encoding. It excludes queue submission and GPU execution.

The upload counters report new source textures and RGBA bytes queued.
Cache hits count reused textures during image resource validation.
An unchanged frame can skip that validation and add no cache hits.
Composition counters report attempts and rows selected for repaint.
Presentation counters report nonempty calls, encoded rectangles, and their pixel areas.
Overlapping rectangles count again. Host-only `GpuBatch::clear` and `fill_rect`
operations do not belong to a renderer and are not included.

Measurements include work from failed or discarded encodes.
They do not prove successful submission, GPU completion, surface presentation,
display refresh, or scanout. Collect input and decode timings separately.
Use GPU timestamp queries or an explicit completion wait for GPU measurements;
do not label these CPU intervals as GPU execution time.

## Rendering checks

Run `cargo run --release --locked --no-default-features --features render-cpu,render-gpu --example gpu_portability -- --backend vulkan`
on a Vulkan host. Use `metal` on macOS or `dx12` on Windows. The probe requires
a hardware adapter. The shared CI entry point compiles and links native Vulkan, Metal and optional DX12 consumers.
For a hosted diagnostic, use `gh workflow run ci.yml --ref main -f mode=gpu -f gpu_scope=portable`.
Add `-f windows=true` for DX12, or select `gpu_scope=dx12` for DX12 only.
Only trusted upstream `main` with `hardware=true` can run the physical Metal probe.
The final integration check requires each selected receipt.
The public `scripts/check-gpu-portability.sh` commands use the same graph locally.
Prepare the pinned Gihon program with `python3 -B scripts/gihon.py --prepare-crate` before the first local check.

For local compilation without linking or GPU access, run
`scripts/check-gpu-portability.sh prepare --target aarch64-apple-darwin` once,
then `scripts/check-gpu-portability.sh check --target aarch64-apple-darwin`.
Use `x86_64-pc-windows-gnu` for Windows. Preparation uses a private Rust toolchain
under the Cargo target directory. For offline checks, cache the source archive
and set `GHOSTTY_ZIG_SYSTEM_DIR` to the populated Zig package directory.

Run `cargo run --release --no-default-features --features render-cpu,render-gpu --example render_scale -- gpu scale`
for eight active sessions, scrolling, alternate-screen updates and a 3840 × 2156
repaint. Replace `gpu` with `cpu` for software rendering. Replace `scale` with
`fidelity` for block and Kitty image checks, or a PNG path for the small benchmark.
Install FantasqueSansM Nerd Font Mono for comparable ligatures. The harness checks
retained output against a fresh render. Batch time includes all active panes.
Draw time ends at submission. Total time includes RGBA readback. Linux DRM
memory counters, when available, are separate from process RSS.

For a matched comparison on Linux, run
`cargo run --release --locked --no-default-features --features render-cpu,render-gpu,native-offscreen,vulkan-interop --example gpu_compare -- --frames 41 --warmup 5 --drm-node /dev/dri/renderD128 --output target/gpu-compare`.
The harness uses separate processes on one GPU. It measures from terminal input
through CPU-owned RGBA readback, not presentation. It saves PNG pairs, raw samples,
process CPU time and per-client DRM memory snapshots. VRAM samples are not peaks.
Use `WGPU_VALIDATION=1` for a separate validation run, not for timing.

For GPU-only measurements, add `--direct --views 1,4,16,32,64` to the
`gpu_compare` arguments. The harness updates independent sessions and views.
It waits for all EGL pbuffer blits or WGPU batches with retained damage copies.
The default matches `ManagedRenderer`: two visible views per submission.
Use `--batch-size N` to compare other sizes on your device.
It reads back the final targets outside the timed region. These measurements
exclude window scheduling, display refresh and scanout.

For image-heavy workloads, run
`cargo run --release --locked --no-default-features --features render-cpu,render-gpu,native-offscreen,vulkan-interop --example gpu_images -- --output target/gpu-images`.
This compares overlapping placements, sparse updates, movement and replacement
with two generated RGBA images. The report separates terminal input from rendering
and GPU completion. Pixel checks and readback run outside the timed region.
`encode_through_submission` excludes the explicit completion wait. On supported
WGPU devices, `gpu_commands` measures the encoded rendering and presentation
interval with GPU timestamps. It excludes preceding queue uploads.

For visual comparisons, run
`cargo run --release --locked --no-default-features --features render-cpu,render-gpu,native-offscreen,vulkan-interop --example gpu_parity -- --output target/gpu-parity`.
Compare the native EGL, WGPU and CPU PNGs and inspect `metrics.json` by region.
The checks distinguish missing or stale content from differences in color and
rasterization. A successful run does not mean the images are identical.

To compare 64 visible terminals with one visible terminal on Linux, run
`cargo run --release --locked --no-default-features --features render-gpu,vulkan-interop --example gpu_managed`.
All 64 sessions receive output in both cases. The example checks restored
pixels outside the timed region. Set `-- --budget-bytes N` to vary retention.

To check repeated resizing, view destruction, device replacement and pool pressure, run
`cargo run --release --locked --no-default-features --features render-cpu,render-gpu,native-offscreen,vulkan-interop --example gpu_stability`.
Add `-- --extended` for 100 batches. The JSONL report records file descriptors,
resident memory and DRM allocations after each batch. Use `-- --help` to adjust
the duration, workload or resource limits.

For the native EGL and DMA-BUF interoperability probe, run
`EGL_PLATFORM=surfaceless cargo run --no-default-features --features render-cpu,native-offscreen --example render_interop`
on a supported Linux GPU. A native texture lease is not a portable DMA-BUF.

## Linux Vulkan transport

For a WGPU terminal producer, enable `render-gpu` and `vulkan-interop`.
For a standalone compositor, use `default-features = false` and enable only
`vulkan-interop`. Both can use `terminal_engine::dmabuf::wgpu` for compatible types.

The producer copies BGRA pixels into a bounded pool of linear DMA-BUF images.
It does not export arbitrary WGPU textures. The consumer waits on the producer's
`sync_file` fence on the GPU. The pool waits for the return fence before reuse.
If all slots are busy, `try_publish` returns `None` instead of blocking.

Use the same physical GPU and a trusted peer. The
[interop guide](https://github.com/reyamira/terminal-engine/blob/main/crates/native/render-interop/README.md) covers ownership, queue
serialization and the `vulkan_process`, `vulkan_export` and `vulkan_ghostty` examples.

## Native preedit

Native EGL draws plain session preedit without sending bytes to the PTY.
It uses Ghostty's grapheme widths, font fallback, and ordinary text shaping.
Combining marks stay with their base; ZWJ sequences and variation selectors retain their cluster widths.
At the right edge, the native suffix policy shifts complete visible clusters left.
It never splits a wide cluster to fit a one-column viewport.
Standalone zero-width clusters do not occupy display cells.
Session preedit rejects control characters; the low-level native renderer omits C0/C1 controls.
After rendering, use `Session::gpu_ime_rect` for the final visible cell in physical, top-left pixels.
When no cluster fits, the anchor stays at the terminal cursor.
Cancellation and detach clear composition; explicit renderer recovery restores accepted composition.
Native EGL does not expose rich attributes, an internal caret, selection, or OS candidate UI.

## Portable display behavior

Use `headless::Target` or `wgpu_renderer::GpuRenderer` for retained updates.
Both draw the session's preedit text without sending it to the PTY. After a
render, use `ime_rect()` for the candidate window. Coordinates include padding
and use physical pixels from the top left. The host owns OS text input.
Live sessions and independent views use their own search matches. Selection
takes precedence. Plain `Frame` excludes search state and image storage.
For detached rendering, call `RenderableFrame::capture` with `FrameCaptureOptions`.
Use `headless::Source` in CPU-only builds or `wgpu_renderer::Source` with WGPU.
Both names expose the same capture source type. For example,
`headless::Source::View(&mut view).capture(&options)` creates a detached capture
without enabling `render-gpu`.
Use `render_captured(&capture)` on CPU or `render(&capture)` on WGPU.

For styled text, call `set_composition(Some(composition))`. Convert platform
caret, selection and style ranges to UTF-8 byte offsets at grapheme boundaries.
Use `cancel_composition()` to hide preedit. Use `set_composition(None)` to
resume session preedit. Native EGL still uses plain composition.

Report focus with `set_focused` and visibility with `set_cursor_visible`.
On terminal activity or `next_deadline()`, render again. DEC mode 2026 holds
the previous image until release or a one-second timeout. A first held frame
has a blank background. Rendering does not stop VT input or frame capture.
For managed views, supply active hold sources even when hidden at expiry.

Set `RenderOptions::appearance` for opacity, contrast, faint text and
cell-relative highlight colors. Screenshots and `RgbaImage` use straight alpha.
Portable WGPU textures and raw `Readback` use premultiplied sRGB code values.
Native EGL readback instead encodes premultiplied linear RGB through sRGB.
`RgbaImage` removes native alpha in linear space before encoding straight sRGB.
Kitty placement compositing runs on the GPU for WGPU, including scaled crops.
`RenderOptions::background_image` takes host-provided RGBA pixels for either
backend. The background covers the viewport, not the surrounding padding.

For portable hyperlink highlighting, pass a zero-based viewport cell to
`set_hyperlink_hover` on a CPU target or GPU renderer. Clear it with `None`
when the pointer leaves. Highlighting never opens a link.

The shader uniforms include `resolution`, `time_seconds`, `frame`, `delta_seconds`,
`viewport_origin`, `viewport_size`, `cell_size` (pixels), `grid_size` (cells)
and `focused` (unsigned flag). The first frame, backward time and resuming
after disabling effects reset the time delta to zero. Focus does not advance time.

Only use trusted application code with `wgpu_renderer::GpuRenderer::set_postprocess_shaders`.
Never pass WGSL from terminal output. Each `PostprocessShader` defines
`fn postprocess(color: vec4<f32>, uv: vec2<f32>) -> vec4<f32>`. Supply time
with `set_postprocess_time` and schedule frames in the host. Active effects
redraw the entire target. Pass an empty shader slice to disable them.

## Shader compatibility

The engine uses `terminal-engine-glyphon` 2.0.2, based on glyphon 0.12 sources in `crates/vendor/glyphon`.
The vertex shader constructs its output directly to avoid invalid SPIR-V layout
decorations on Vulkan 1.3. See [wgpu #7696](https://github.com/gfx-rs/wgpu/issues/7696).

## Related guidance

See [diagnostics and errors](diagnostics.md), [compatibility and stability](compatibility.md), and the [capability index](../README.md).
