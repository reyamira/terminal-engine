# Linux GPU interoperability

Use `terminal_engine::dmabuf` on Linux to share GPU images between WGPU devices
or processes. The transport does not need a window or a display server.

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

# Native Ghostty EGL export to a Vulkan compositor.
cargo run --release --locked --no-default-features --features native-offscreen,render-gpu,vulkan-interop \
  --example vulkan_ghostty -- /dev/dri/renderD128 40 8 4

# Separate WGPU devices in the same process.
cargo run --release --locked --no-default-features --features render-gpu,vulkan-interop \
  --example vulkan_export -- /dev/dri/renderD128 80 24 6

# Separate producer and compositor processes.
cargo run --release --locked --no-default-features --features render-gpu,vulkan-interop \
  --example vulkan_process -- /dev/dri/renderD128 80 24 6

# A compositor can use the transport without Ghostty, Zig, or glyphon.
cargo build --release --locked --no-default-features --features vulkan-interop --lib

# Focused native lifetime proof, without Ghostty or a display server.
cargo test --release --locked -p terminal-engine-render-interop \
  native::tests::vulkan_nonblocking_retirement -- --ignored --exact
```

The terminal rendering examples use Ghostty and Zig. Only the native EGL probe needs the offscreen system libraries.
The library-only build and focused retirement test do not need Ghostty or Zig.

The examples accept `render-node columns rows iterations`. Use positive dimensions.
The single-process Vulkan example uses three slots and needs at least four frames.
Six frames exercise two full batches.

`WGPU_VALIDATION=1` enables Vulkan validation. It requires the installed Khronos validation layer.

## Public Rust API

Enable `vulkan-interop` for the transport. Add `render-gpu` on the terminal
producer if you need glyphon rendering. Use `terminal_engine::dmabuf::wgpu`
for matching WGPU types. For direct use, depend on `terminal-engine-render-interop` and import `render_interop`.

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

Do not destroy the imported texture, or submit texture clones after release or abandonment. Keep both devices and application-owned queues alive through completion.

### External consumers and FD transport

For two trusted processes, use `transport::Channel` on a private Unix
`SOCK_SEQPACKET` socket. Set the physical-device UUID, a deadline and local
`transport::Limits` on both ends. The limits cover width, height, slot count
and bytes per allocation. Do not use peer data to set these limits.

1. Give each connection one export pool. Give each slot increasing revision numbers.
2. Call `transport::Producer::send` with the owned lease. The producer keeps it
   while the socket transfers descriptors with `SCM_RIGHTS`.
3. Call `transport::Consumer::receive` to get the frame and acquire fence.
   Submit the GPU wait before sampling. Release ownership after the final read.
4. Call `Consumer::release` with the frame metadata and release fence.
5. Call `Producer::receive_release` to match the release to the outstanding
   slot and revision. Reclaim the storage only after the fence succeeds.

On disconnect, drop the producer to quarantine outstanding slots. Start a new
pool for a new peer. The transport cannot revoke previously transferred FDs.

### Other compositors

`ExportLease::descriptor()` returns a `FrameDescriptor` with independent owned DMA-BUF and acquire-fence descriptors.

`FrameInfo` supplies width, height, stride, offset, fourcc, modifier, revision, and slot index.

Transport both descriptors through an FD-capable channel, such as Unix `SCM_RIGHTS`. Keep the original storage lease until consumer release.

`SyncFile::into_owned_fd()` transfers fence ownership to an external API. `None` represents an already-signalled fence, equivalent to Vulkan FD `-1`.

External consumers must import or otherwise wait on the acquire fence before GPU reads. They must also acquire external image ownership.

After final use, consumers must release ownership to `VK_QUEUE_FAMILY_EXTERNAL` in `GENERAL` layout and export their completion fence.

`SyncFile::from_owned_fd()` validates an incoming sync_file and takes ownership. It rejects unrelated descriptors and reported fence errors.

`ExportLease::release_after(fence)` accepts that owned consumer fence. This method is unsafe because external ownership and final use cannot be verified locally.

`vulkan::import_fd` and the ownership helpers expose the lower-level unsafe Vulkan import boundary. They do not supply synchronization automatically.

Only exchange descriptors with trusted peers. A valid packet cannot establish
that a peer released its Vulkan ownership or stopped accessing the storage.

### Completion, cleanup, and errors

`ExportPool::completion_fds()` returns owned duplicates of pending release FDs for an application event loop.

When a completion FD becomes readable, call `reclaim()`. `try_publish()` also performs this nonblocking completion check.

`SyncFile::is_signalled()` checks readiness once. None of these methods waits or runs a polling loop.

Only a successful consumer fence permits storage reuse. The next producer copy also imports and waits on that release fence.

Before reimporting a release fence, the producer checks local submission completion. If its previous wait semaphore remains in use, it creates a new semaphore and retires the old one through the queue.

WGPU tracks imported textures in the acquire submission, including its raw ownership barrier. Dropping an abandoned frame therefore does not destroy an image still in use.

Queue completion callbacks own native semaphore and export-allocation guards. They do not own WGPU devices, queues, textures, pools, or leases. No callback/device reference cycle keeps a device alive.

Dropping `ConsumerFrame`, `ReleasedFrame`, `ImportedLease`, or the final pool owner does not poll or wait for the GPU. Abandoning an import still quarantines its producer slot.

Normal queue submissions or device polling run completion callbacks. Continued submissions retire completed native resources; no global retirement list, worker, or resource cap is added.

`ReleasedFrame::reclaim()` reports whether native semaphore retirement completed. Keeping this frame is optional; dropping it early leaves tracked image cleanup with WGPU.

For explicit shutdown, first drop frames and pools. Keep each application-owned queue alive, then call `native::shutdown(&device, timeout)` once per device. Each call has one supplied timeout, not a timeout per frame.

A timeout or poll error does not authorize native destruction. Pending callbacks remain with WGPU until completion or queue teardown. A failed submission removes staged semaphore waits and signals before returning `RecoveryRequired`.

WGPU 31 invokes late completion callbacks during final queue teardown, before its raw device is destroyed. Its own last-queue destructor can wait without a timeout. This library cannot bound that upstream destructor; keep queue ownership explicit and service completion before dropping it.

If submission unwinds, completion tracking can be uncertain. The implementation retains affected raw handles until native device teardown rather than risking early destruction. This exceptional path can retain resources; it does not retain a WGPU device through a callback.

Vulkan takes ownership of imported semaphore FDs only after a successful import.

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

The focused retirement test drops released frames before polling, repeats slot reuse, abandons acquired imports, checks a rejected release on a logically destroyed device, preserves resources after a polling error, and checks callbacks registered after GPU completion.

The Ghostty example uses bounded diagnostic fence waits.

## Constraints

This library targets Linux, Vulkan, and WGPU 31. It does not export arbitrary allocator-managed WGPU textures.

It requires single-plane `DRM_FORMAT_ARGB8888`, modifier `LINEAR`, dedicated device-local memory, and matching physical devices.

The driver must support DMA-BUF, external-memory-FD, DRM-format-modifier, and external-semaphore-FD extensions.

Device creation queries sync_file import/export support. Allocation and import query external format support and extent limits.

Unsupported configurations fail. There is no CPU rendering or implicit-sync fallback.

A compositor must negotiate its accepted formats and modifiers. This path does not establish scanout support or cross-GPU support.

The terminal's `render-gpu` feature uses the `terminal-engine-glyphon` package with a shader fix for Naga/SPIR-V validation.

## Hardware result

The probes ran on AMD Radeon RX 9070 XT, RADV GFX1201, Mesa 26.3.2-arch3.2, using `/dev/dri/renderD128`.

With `WGPU_VALIDATION=1`, the native probe compared six 848×576 revisions byte-for-byte. Every revision changed pixels.

Three slots completed six leases and three reuses. All slots returned available. Checks enforced backpressure, rejected invalid inputs, and denied abandoned-slot reuse.

The run observed two unsignalled consumer releases. Neither allowed early reclamation. FD count remained unchanged after the first batch.

The final native run reported no Khronos validation errors, including no shader or native semaphore lifetime errors.

The default Ghostty probe also passed four 440×208 revisions with validation enabled. It completed one allocation and three reuses.

RADV printed its non-conformant-driver warning. That warning is distinct from a Vulkan validation error.
