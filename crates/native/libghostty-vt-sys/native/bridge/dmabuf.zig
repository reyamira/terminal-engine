const std = @import("std");
const gl = @import("opengl");
const alloc = std.heap.page_allocator;
const egl = @import("device.zig");
const producer = @import("context.zig");

const Dmabuf = extern struct {
    fd: c_int = -1,
    width: u32 = 0,
    height: u32 = 0,
    stride: u32 = 0,
    offset: u32 = 0,
    fourcc: u32 = 0,
    modifier: u64 = 0,
    fence: c_int = -1,
};
const ExportStats = extern struct {
    allocations: u64 = 0,
    reuses: u64 = 0,
    submissions: u64 = 0,
    allocated_bytes: u64 = 0,
    peak_bytes: u64 = 0,
    reuse_polls: u64 = 0,
};
extern fn gizmo_dmabuf_pool_new(node: [*:0]const u8, count: u32, budget: u64, out: *?*anyopaque) c_int;
extern fn gizmo_dmabuf_pool_copy(pool: *anyopaque, index: u32, idle: [*]const u8, source: u32, width: u32, height: u32, out: *Dmabuf) c_int;
extern fn gizmo_dmabuf_pool_stats(pool: *anyopaque, out: *ExportStats) void;
extern fn gizmo_dmabuf_pool_free(pool: *anyopaque, lost: c_int) void;
extern fn gizmo_dmabuf_error() [*:0]const u8;
extern fn gizmo_dmabuf_error_kind() u32;

const ExportPool = struct {
    device: *egl.SharedDevice,
    context: *gl.egl.Context,
    native: ?*anyopaque = null,
    context_destroyed: bool = false,
    source_identity: u64,
    stats: ExportStats = .{},
};
fn exportEnter(pool: *ExportPool) !void {
    try egl.requireDevice(pool.device);
    try gl.egl.bindApi(gl.egl.c.EGL_OPENGL_API);
    try pool.device.gpu.display.makeCurrent(null, null, pool.context);
    _ = try gl.glad.load(&gl.egl.getProcAddress);
    gl.glad.loss = &pool.device.loss;
}
fn exportExit(pool: *ExportPool) void {
    pool.device.gpu.display.releaseCurrent();
    gl.glad.unload();
}

export fn gizmo_gpu_dmabuf_pool_new(self: *producer.Context, node: [*:0]const u8, count: u32, budget: u64, out: *?*ExportPool) u32 {
    out.* = null;
    egl.requireDevice(self.device) catch |err| return egl.failure(err);
    if (self.resources_released or self.poisoned) return egl.failure(error.IncompatibleFrame);
    const current = egl.Current.save();
    defer current.restore();
    const pool = alloc.create(ExportPool) catch return egl.failure(error.OutOfMemory);
    const context = egl.createSharedContext(self.device, self.gpu.api.egl_context) catch |err| {
        alloc.destroy(pool);
        return egl.deviceFailure(self.device, err);
    };
    pool.* = .{ .device = self.device, .context = context, .source_identity = self.identity };
    exportEnter(pool) catch |err| {
        context.destroy(self.device.gpu.display) catch {};
        alloc.destroy(pool);
        return egl.deviceFailure(self.device, err);
    };
    const status = gizmo_dmabuf_pool_new(node, count, budget, &pool.native);
    exportExit(pool);
    if (status != 0) {
        context.destroy(self.device.gpu.display) catch {};
        alloc.destroy(pool);
        if (status == 2) return egl.deviceFailure(self.device, error.ContextLost);
        egl.last_error = std.mem.span(gizmo_dmabuf_error());
        egl.last_error_kind = gizmo_dmabuf_error_kind();
        return 1;
    }
    egl.retainDevice(pool.device);
    out.* = pool;
    return 0;
}
export fn gizmo_gpu_dmabuf_pool_copy(pool: *ExportPool, self: *producer.Context, index: u32, idle: [*]const u8, out: *Dmabuf, completion: *gl.c.GLsync) u32 {
    out.* = .{};
    completion.* = null;
    egl.requireDevice(self.device) catch |err| return egl.failure(err);
    if (pool.device != self.device or pool.source_identity != self.identity or !self.leased or self.poisoned) return egl.failure(error.IncompatibleFrame);
    if (pool.native == null) return egl.failure(error.CleanupPending);
    const current = egl.Current.save();
    defer current.restore();
    exportEnter(pool) catch |err| return egl.deviceFailure(pool.device, err);
    defer exportExit(pool);
    const frame = self.frame.?.texture;
    gl.glad.context.WaitSync.?(frame.fence, 0, gl.c.GL_TIMEOUT_IGNORED);
    self.stats.waits += 1;
    const status = gizmo_dmabuf_pool_copy(pool.native.?, index, idle, frame.id, frame.width, frame.height, out);
    if (status == 2) {
        gl.glad.abandon = true;
        return egl.deviceFailure(pool.device, error.ContextLost);
    }
    if (status == 3) return 3;
    // This fence protects source reuse after the pool context's copy, including a failed export.
    completion.* = gl.glad.context.FenceSync.?(gl.c.GL_SYNC_GPU_COMMANDS_COMPLETE, 0) orelse {
        self.poisoned = true;
        if (out.fd >= 0) _ = std.posix.system.close(out.fd);
        if (out.fence >= 0) _ = std.posix.system.close(out.fence);
        out.* = .{};
        return egl.failure(error.FenceFailed);
    };
    gl.glad.context.Flush.?();
    egl.checkReset(pool.device, self.reset) catch |err| {
        if (out.fd >= 0) _ = std.posix.system.close(out.fd);
        if (out.fence >= 0) _ = std.posix.system.close(out.fence);
        out.* = .{};
        return egl.deviceFailure(pool.device, err);
    };
    if (status != 0) {
        egl.last_error = std.mem.span(gizmo_dmabuf_error());
        egl.last_error_kind = gizmo_dmabuf_error_kind();
        return 1;
    }
    return 0;
}
export fn gizmo_gpu_dmabuf_pool_stats(pool: *ExportPool, out: *ExportStats) void {
    if (pool.native) |native| gizmo_dmabuf_pool_stats(native, &pool.stats);
    out.* = pool.stats;
}
export fn gizmo_gpu_dmabuf_pool_free(pool: *ExportPool) u32 {
    const current = egl.Current.save();
    defer current.restore();
    if (pool.native) |native| {
        const lost = pool.device.loss.load(.acquire) != 0;
        if (!lost) exportEnter(pool) catch |err| return egl.deviceFailure(pool.device, err);
        gizmo_dmabuf_pool_stats(native, &pool.stats);
        gizmo_dmabuf_pool_free(native, @intFromBool(lost));
        if (!lost) exportExit(pool);
        pool.native = null;
        pool.stats.allocated_bytes = 0;
    }
    if (!pool.context_destroyed) {
        pool.context.destroy(pool.device.gpu.display) catch |err| return egl.deviceFailure(pool.device, err);
        pool.context_destroyed = true;
    }
    egl.releaseDevice(pool.device) catch |err| return egl.failure(err);
    alloc.destroy(pool);
    return 0;
}
