//! Synchronous, thread-affine VT snapshot borrowing and EGL texture leases.

comptime {
    _ = @import("gizmo_gpu/device.zig");
    _ = @import("gizmo_gpu/render.zig");
    _ = @import("gizmo_gpu/presentation.zig");
    _ = @import("gizmo_gpu/dmabuf.zig");
    _ = @import("gizmo_gpu/context.zig");
}
