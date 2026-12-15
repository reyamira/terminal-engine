# Linux GPU interoperability probes

These probes use a real DRM render node. They do not open a window or change desktop applications.

## Repeat commands

Run from the repository root:

```sh
cd -P .
export CARGO_TARGET_DIR="$PWD/target/graphics"
export GHOSTTY_SOURCE_ARCHIVE="$PWD/target/sources/ghostty.tar.gz"
export GHOSTTY_ZIG_SYSTEM_DIR="$PWD/target/sources/deps"
export EGL_PLATFORM=surfaceless
export GIZMO_DRM_RENDER_NODE=/dev/dri/renderD128
unset DISPLAY WAYLAND_DISPLAY

# Existing Ghostty EGL export -> WGPU Vulkan composition probe remains the default.
cargo run --release --manifest-path experiments/render/interop/Cargo.toml -- /dev/dri/renderD128 40 8 4

# Production glyphon renderer -> native Vulkan DMA-BUF -> independent compositor.
cargo run --release --manifest-path experiments/render/interop/Cargo.toml \
  --bin native-export -- /dev/dri/renderD128 40 8 4
```

The source archive and Zig dependencies must already exist at the configured paths.

Both commands accept `render-node columns rows iterations`. Dimensions must be positive. Use at least two iterations to check reuse.

Set `WGPU_VALIDATION=1` to enable Vulkan validation for either probe. Validation requires the installed Khronos validation layer.

## Native allocation path

`native-export` uses the production `terminal_engine::wgpu_renderer` API with application-owned WGPU devices and queues.

The producer and compositor select the same physical device by the DRM device number, not the adapter name.

The compositor owns an independent Vulkan instance, logical device, queue, imported texture, and sampling pipeline.

The producer renders into its ordinary RGBA WGPU texture. A GPU pass converts it to BGRA without CPU pixel transfer.

A native Vulkan command copies that result into a dedicated, exportable, linear BGRA8 image.

The allocation uses `VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT`. It exports an FD with `vkGetMemoryFdKHR`.

The compositor duplicates and imports that FD. It samples the imported image into its own output texture.

Diagnostic readbacks compare every output byte with the production renderer's texture. Each revision must change pixels.

One native allocation serves all revisions. A storage lease prevents reuse until the compositor releases ownership and completes its queue work.

## Synchronization and safety limits

All native allocation and copy operations live in `src/native.rs`. The existing importer remains in `src/vulkan.rs`.

The producer releases the image to `VK_QUEUE_FAMILY_EXTERNAL` in `GENERAL` layout. The consumer explicitly acquires and releases that ownership.

The probe waits for a bounded WGPU submission-completion fence before import and before storage reuse.

It does not depend on implicit DMA-BUF synchronization. It does not export or import `sync_file` fences.

The fence waits block the CPU. They prove safe storage reuse, not an asynchronous compositor scheduling design.

The importer duplicates the DMA-BUF FD. The storage lease remains active until consumer release completes.

Dropping an unfinished lease leaves its allocation busy. The probe does not silently reuse failed work.

## Replacement constraints

An ordinary WGPU texture is not an exportable DMA-BUF. Its allocator lacks the required external image and memory flags.

This path therefore retains a native Vulkan allocation boundary and adds a GPU conversion and copy.

The driver must support the DMA-BUF, external-memory-FD, and DRM-format-modifier extensions on the WGPU-created logical device.

The probe requires single-plane `DRM_FORMAT_ARGB8888`, modifier `LINEAR`, device-local dedicated memory, and matching physical devices.

It queries external import/export support and image extent limits before allocation. Unsupported configurations fail instead of using CPU rendering.

A real compositor must negotiate its accepted formats and modifiers. This experiment does not establish scanout support or cross-GPU support.

The compositor is independent at the Vulkan-device boundary, but runs in the same process. Cross-process FD transport is not tested.

Production asynchronous export needs explicit acquire/release fence transport, cancellation handling, retained leases, and pool exhaustion behavior.

WGPU's logical device does not provide a portable DMA-BUF export API. Native Vulkan access ties this proof to WGPU 30 and Linux.

This experiment does not replace the existing Ghostty GPU export API. It tests the native allocation path that a glyphon replacement would require.

## Hardware result

The probes ran on AMD Radeon RX 9070 XT, RADV GFX1201, Mesa 26.3.2-arch3.2, with `/dev/dri/renderD128`.

The native probe compared four 448×224 revisions byte-for-byte. All comparisons passed, and every revision changed pixels.

One 401,408-byte native allocation completed four leases and three storage reuses. Its stride was 1,792 bytes, with offset zero.

The original Ghostty probe compared four 440×208 revisions byte-for-byte. It completed one allocation and three reuses without validation errors.

The native probe passed its pixel and lease checks with `WGPU_VALIDATION=1`. It did not pass validation without errors.

During production glyphon renderer creation, the Khronos layer reported `VUID-StandaloneSpirv-None-10684`, message ID `0xb210f7c2`:

```text
vkCreateShaderModule(): pCreateInfo->pCode (spirv-val produced an error):
Invalid explicit layout decorations on type '10[%10]', the Function storage class has an explicit layout from the Offset decoration
  %97 = OpVariable %_ptr_Function__struct_10 Function %99
```

The warning occurred before native allocation, during `resources.renderer(options)`. Native allocation, copying, importing, and ownership transfers produced no validation errors.

This matches [open WGPU/Naga issue #7696](https://github.com/gfx-rs/wgpu/issues/7696), which still affects Naga 30.0.2.

Naga emits invalid aggregate layout decorations for Function variables with SPIR-V 1.5 or later. WGPU selects SPIR-V 1.6 on this Vulkan device.

The probe does not suppress the warning, downgrade validation, or modify dependency sources. The upstream issue remains a production adoption constraint.
