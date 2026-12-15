# Linux GPU interoperability

This package provides a public Rust library and two real-hardware probes. It does not open windows or change desktop applications.

## Repeat commands

Run from the repository root:

```sh
cd -P .
export CARGO_TARGET_DIR="$PWD/target/graphics"
export GHOSTTY_SOURCE_ARCHIVE="$PWD/target/sources/ghostty.tar.gz"
export GHOSTTY_ZIG_SYSTEM_DIR="$PWD/target/sources/deps"
export EGL_PLATFORM=surfaceless
export GIZMO_DRM_RENDER_NODE=/dev/dri/renderD128
export WGPU_VALIDATION=1
unset DISPLAY WAYLAND_DISPLAY

# Existing Ghostty EGL export -> WGPU Vulkan composition remains the default.
cargo run --release --manifest-path experiments/render/interop/Cargo.toml -- /dev/dri/renderD128 40 8 4

# Production glyphon -> asynchronous pooled DMA-BUF -> independent compositor.
cargo run --release --manifest-path experiments/render/interop/Cargo.toml \
  --bin native-export -- /dev/dri/renderD128 80 24 6

# Build only the reusable library, without the terminal/Ghostty probe dependency.
cargo build --release --manifest-path experiments/render/interop/Cargo.toml \
  --lib --no-default-features
```

The probes require the configured Ghostty source archive and Zig dependencies. The library-only build does not require them.

Both probes accept `render-node columns rows iterations`. Dimensions must be positive. The native probe requires at least four revisions.

The native probe uses three storage slots. Six revisions check two full batches and three storage reuses.

`WGPU_VALIDATION=1` enables Vulkan validation. It requires the installed Khronos validation layer.

## Public Rust API

External projects can depend on `render-interop` by path, with `default-features = false`. Import the library as `render_interop`.

The `probes` feature enables both binaries and their production terminal renderer dependency. It remains enabled by default.

### Device and storage

- `vulkan::explicit_sync_device(render_node)` creates an application-owned WGPU device and queue with the required external semaphore extension.
- `native::ExportPool::new(device, queue, width, height, slots)` allocates fixed-size, dedicated native storage.
- `ExportPool::try_publish(source, revision)` submits a GPU copy and returns an owned `ExportLease`.
- `try_publish` returns `None` when every slot is leased, pending, or quarantined. It does not allocate extra slots or wait.
- `ExportPool::stats()` reports available, leased, pending, quarantined, completed, and reused slots.

`new` and `try_publish` are unsafe native boundaries. The source must belong to the producer device.

For each queue, serialize application submissions with API methods that use that queue. This includes submissions from completion callbacks.

The HAL stages semaphore waits and signals for the next WGPU submission. Concurrent queue submissions can consume them incorrectly.

The source must be single-sample `Bgra8Unorm`, with matching extent and `COPY_SRC` usage. Do not destroy it before lease completion.

Later producer submissions can update the same source texture. Queue order keeps each export copy before the next update.

The pool mutex is not held during WGPU queue submissions. Completion callbacks can drop other leases without that lock blocking them.

### Independent WGPU consumer

`ExportLease::acquire(consumer_device, consumer_queue)` imports storage and submits a GPU wait on its producer sync_file.

It then acquires `VK_QUEUE_FAMILY_EXTERNAL` ownership. It does not wait for producer completion on the CPU.

This unsafe method requires a matching physical device and a matching consumer device/queue pair. It checks the physical device UUID.

`ImportedLease::texture()` exposes the read-only imported texture. Submit consumer sampling or copy work before release.

`ImportedLease::release()` normalizes the tracked image layout, releases ownership, and exports an owned consumer `SyncFile`.

Do not destroy the imported texture, or use texture clones after release. Keep both devices alive through their leases.

### External consumers and FD transport

`ExportLease::descriptor()` returns a `FrameDescriptor` with independent owned DMA-BUF and acquire-fence descriptors.

`FrameInfo` supplies width, height, stride, offset, fourcc, modifier, revision, and slot index.

Transport both descriptors through an FD-capable channel, such as Unix `SCM_RIGHTS`. Keep the original storage lease until consumer release.

`SyncFile::into_owned_fd()` transfers fence ownership to an external API. `None` represents an already-signalled fence, equivalent to Vulkan FD `-1`.

External consumers must import or otherwise wait on the acquire fence before GPU reads. They must also acquire external image ownership.

After final use, consumers must release ownership to `VK_QUEUE_FAMILY_EXTERNAL` in `GENERAL` layout and export their completion fence.

`SyncFile::from_owned_fd()` validates an incoming sync_file and takes ownership. It rejects unrelated descriptors and reported fence errors.

`ExportLease::release_after(fence)` accepts that owned consumer fence. This method is unsafe because external ownership and final use cannot be verified locally.

`vulkan::import_fd` and the ownership helpers expose the lower-level unsafe Vulkan import boundary. They do not supply synchronization automatically.

The probe verifies independent logical devices in one process. It does not test cross-process FD transport.

### Completion, cleanup, and errors

`ExportPool::completion_fds()` returns owned duplicates of pending release FDs for an application event loop.

When a completion FD becomes readable, call `reclaim()`. `try_publish()` also performs this nonblocking completion check.

`SyncFile::is_signalled()` checks readiness once. None of these methods waits or runs a polling loop.

Only a successful consumer fence permits storage reuse. The next producer copy also imports and waits on that release fence.

Imported textures and native semaphores remain retained until WGPU observes local submission completion. Storage readiness alone does not destroy semaphore objects.

Normal WGPU completion callbacks retire these objects. Native resource destruction waits for local device idle only during pool shutdown.

Every owned FD closes on drop. Vulkan takes ownership of imported semaphore FDs only after a successful import.

Dropping an unfinished lease quarantines its slot. Publication, import, and fence errors cannot silently permit early reuse.

Quarantined slots remain unavailable until pool shutdown. They are not automatically cancelled because external consumers can retain transferred descriptors.

## Native allocation path

The native probe uses the production `terminal_engine::wgpu_renderer` API and actual glyphon rendering.

The producer renders an ordinary RGBA WGPU texture. A GPU presentation pass converts it to BGRA.

A native Vulkan command copies BGRA into a dedicated, exportable, linear image. No CPU pixel transfer occurs in the transport path.

`vkGetMemoryFdKHR` exports its DMA-BUF. Binary Vulkan semaphores export producer and consumer fences as `SYNC_FD` handles.

`vulkan::explicit_sync_device` adds `VK_KHR_external_semaphore_fd` through WGPU HAL's device-creation callback. It preserves WGPU's requested extensions and features.

Each consumer import uses temporary semaphore payloads and explicit queue-family ownership transfers. Implicit DMA-BUF synchronization is not assumed.

The probe holds three revisions before consumer release, checks exhaustion, and compares every output byte with production renderer snapshots.

Diagnostic GPU readbacks wait once per batch and device. These waits are separate from the nonblocking export and release API.

The unchanged default Ghostty probe still uses its original bounded, blocking diagnostic fence waits.

## Constraints

This library targets Linux, Vulkan, and WGPU 30. It does not export arbitrary allocator-managed WGPU textures.

It requires single-plane `DRM_FORMAT_ARGB8888`, modifier `LINEAR`, dedicated device-local memory, and matching physical devices.

The driver must support DMA-BUF, external-memory-FD, DRM-format-modifier, and external-semaphore-FD extensions.

Device creation queries sync_file import/export support. Allocation and import query external format support and extent limits.

Unsupported configurations fail. There is no CPU rendering or implicit-sync fallback.

A compositor must negotiate its accepted formats and modifiers. This path does not establish scanout support or cross-GPU support.

The repository uses its local patched glyphon dependency. The production shader fix avoids the prior Naga/SPIR-V validation error without disabling validation.

## Hardware result

The probes ran on AMD Radeon RX 9070 XT, RADV GFX1201, Mesa 26.3.2-arch3.2, using `/dev/dri/renderD128`.

With `WGPU_VALIDATION=1`, the native probe compared six 848×576 revisions byte-for-byte. Every revision changed pixels.

Three slots completed six leases and three reuses. All slots returned available. Checks enforced backpressure, rejected invalid inputs, and denied abandoned-slot reuse.

The run observed two unsignalled consumer releases. Neither allowed early reclamation. FD count remained unchanged after the first batch.

The final native run reported no Khronos validation errors, including no shader or native semaphore lifetime errors.

The default Ghostty probe also passed four 440×208 revisions with validation enabled. It completed one allocation and three reuses.

RADV printed its non-conformant-driver warning. That warning is distinct from a Vulkan validation error.
