const std = @import("std");
const renderer = @import("../renderer.zig");
const runtime = @import("../gizmo_runtime.zig");
const gl = @import("opengl");
const alloc = std.heap.page_allocator;
const egl = @import("device.zig");
const producer = @import("context.zig");

const Pixels = extern struct { data: ?[*]const u8 = null, len: usize = 0, width: u32 = 0, height: u32 = 0 };

const Host = struct {
    device: *egl.SharedDevice,
    context: *gl.egl.Context,
    source_identity: u64,
    target: renderer.OpenGL.Target,
    source_fbo: gl.Framebuffer,
    pixels: []u8 = &.{},
    presentations: u64 = 0,
    readbacks: u64 = 0,
    resources_released: bool = false,
    context_destroyed: bool = false,
    reset: ?egl.Reset = null,
};

export fn gizmo_gpu_host_device_state(host: *Host, out: *egl.DeviceState) void {
    out.* = egl.deviceState(host.device);
}
export fn gizmo_gpu_host_device_lost(host: *Host) void {
    _ = host.device.loss.cmpxchgStrong(0, 1, .release, .monotonic);
}

fn readTexture(texture: u32, width: u32, height: u32, storage: *[]u8, out: *Pixels) !void {
    const framebuffer = try gl.Framebuffer.create();
    defer framebuffer.destroy();
    const bound = try framebuffer.bind(.read);
    defer bound.unbind();
    try bound.texture2D(.color0, .@"2d", .{ .id = texture }, 0);
    const len = try std.math.mul(usize, try std.math.mul(usize, width, height), 4);
    if (storage.len != len) {
        const next = try alloc.alloc(u8, len);
        alloc.free(storage.*);
        storage.* = next;
    }
    try gl.readPixels(0, 0, @intCast(width), @intCast(height), .rgba, .unsigned_byte, storage.ptr);
    out.* = .{ .data = storage.ptr, .len = len, .width = width, .height = height };
}
// Readback-specific readiness status, shared with the Rust offscreen ABI.
const readback_no_frame: u32 = 2;
export fn gizmo_gpu_readback(self: *producer.Context, out: *Pixels) u32 {
    const current = egl.Current.save();
    defer current.restore();
    out.* = .{};
    egl.requireDevice(self.device) catch |err| return egl.failure(err);
    if (self.resources_released) return egl.failure(error.CleanupPending);
    if (self.latest.texture == 0) {
        _ = egl.failure(error.NoFrame);
        return readback_no_frame;
    }
    runtime.enter(self.io.io());
    defer runtime.leave();
    self.gpu.api.threadEnter(&self.surface) catch |err| return egl.deviceFailure(self.device, err);
    defer self.gpu.api.threadExit();
    gl.glad.loss = &self.device.loss;
    egl.checkReset(self.device, self.reset) catch |err| return egl.deviceFailure(self.device, err);
    const frame = self.latest;
    readTexture(frame.texture, frame.width, frame.height, &self.pixels, out) catch |err| return egl.deviceFailure(self.device, err);
    self.stats.readbacks += 1;
    return 0;
}
fn hostEnter(self: *Host) !void {
    try egl.requireDevice(self.device);
    if (self.resources_released) return error.CleanupPending;
    try gl.egl.bindApi(gl.egl.c.EGL_OPENGL_API);
    try self.device.gpu.display.makeCurrent(null, null, self.context);
    _ = try gl.glad.load(&gl.egl.getProcAddress);
    gl.glad.loss = &self.device.loss;
    try egl.checkReset(self.device, self.reset);
}
fn hostExit(self: *Host) void {
    self.device.gpu.display.releaseCurrent();
    gl.glad.unload();
}
export fn gizmo_gpu_host_new(self: *producer.Context, out: *?*Host) u32 {
    const current = egl.Current.save();
    defer current.restore();
    out.* = null;
    egl.requireDevice(self.device) catch |err| return egl.failure(err);
    if (self.resources_released) return egl.failure(error.CleanupPending);
    if (self.poisoned) return egl.failure(error.Poisoned);
    const host = alloc.create(Host) catch return egl.failure(error.OutOfMemory);
    host.device = self.device;
    host.source_identity = self.identity;
    host.pixels = &.{};
    host.presentations = 0;
    host.readbacks = 0;
    host.resources_released = false;
    host.context_destroyed = false;
    host.reset = null;
    initializeHost(host, self.gpu.api.egl_context) catch |err| {
        alloc.destroy(host);
        return egl.deviceFailure(self.device, err);
    };
    egl.retainDevice(host.device);
    out.* = host;
    return 0;
}
fn initializeHost(host: *Host, share: *gl.egl.Context) !void {
    host.context = try egl.createSharedContext(host.device, share);
    errdefer host.context.destroy(host.device.gpu.display) catch {};
    try hostEnter(host);
    defer hostExit(host);
    host.reset = try egl.findReset();
    host.target = try renderer.OpenGL.Target.init(.{ .width = 1, .height = 1 });
    errdefer host.target.deinit();
    host.source_fbo = try gl.Framebuffer.create();
}

export fn gizmo_gpu_host_present(host: *Host, self: *producer.Context, completion: *gl.c.GLsync) u32 {
    const current = egl.Current.save();
    defer current.restore();
    completion.* = null;
    egl.requireDevice(host.device) catch |err| return egl.failure(err);
    egl.requireDevice(self.device) catch |err| return egl.failure(err);
    if (host.device != self.device) return egl.failure(error.IncompatibleDeviceGeneration);
    if (host.source_identity != self.identity or !self.leased or self.poisoned) return egl.failure(error.IncompatibleFrame);
    hostEnter(host) catch |err| {
        self.poisoned = true;
        return egl.deviceFailure(host.device, err);
    };
    defer hostExit(host);
    present(host, self, completion) catch |err| {
        self.poisoned = true;
        return egl.deviceFailure(host.device, err);
    };
    egl.checkReset(host.device, host.reset) catch |err| return egl.deviceFailure(host.device, err);
    return 0;
}
fn present(host: *Host, self: *producer.Context, completion: *gl.c.GLsync) !void {
    const frame = self.frame.?.texture;
    gl.glad.context.WaitSync.?(frame.fence, 0, gl.c.GL_TIMEOUT_IGNORED);
    self.stats.waits += 1;
    if (host.target.width != frame.width or host.target.height != frame.height) {
        const target = try renderer.OpenGL.Target.init(.{ .width = frame.width, .height = frame.height });
        host.target.deinit();
        host.target = target;
    }
    try gl.disable(gl.c.GL_FRAMEBUFFER_SRGB);
    const read = try host.source_fbo.bind(.read);
    defer read.unbind();
    try read.texture2D(.color0, .@"2d", .{ .id = frame.id }, 0);
    const draw = try host.target.framebuffer.bind(.draw);
    defer draw.unbind();
    try gl.blitFramebuffer(0, 0, @intCast(frame.width), @intCast(frame.height), 0, 0, @intCast(frame.width), @intCast(frame.height), .{ .color_buffer_bit = true }, .nearest);
    try gl.errors.getError();
    completion.* = gl.glad.context.FenceSync.?(gl.c.GL_SYNC_GPU_COMMANDS_COMPLETE, 0) orelse return error.FenceFailed;
    gl.glad.context.Flush.?();
    // Check after framebuffer defers have restored their bindings.
    host.presentations += 1;
}
export fn gizmo_gpu_host_readback(host: *Host, out: *Pixels) u32 {
    const current = egl.Current.save();
    defer current.restore();
    hostEnter(host) catch |err| return egl.deviceFailure(host.device, err);
    defer hostExit(host);
    readTexture(host.target.texture.id, @intCast(host.target.width), @intCast(host.target.height), &host.pixels, out) catch |err| return egl.deviceFailure(host.device, err);
    host.readbacks += 1;
    return 0;
}
export fn gizmo_gpu_host_free(host: *Host) u32 {
    const current = egl.Current.save();
    defer current.restore();
    if (!host.resources_released) {
        if (host.device.loss.load(.acquire) == 0) {
            hostEnter(host) catch |err| return egl.deviceFailure(host.device, err);
            host.target.deinit();
            host.source_fbo.destroy();
            hostExit(host);
        }
        host.resources_released = true;
    }
    if (!host.context_destroyed) {
        host.context.destroy(host.device.gpu.display) catch |err| return egl.deviceFailure(host.device, err);
        host.context_destroyed = true;
    }
    egl.releaseDevice(host.device) catch |err| return egl.failure(err);
    alloc.free(host.pixels);
    alloc.destroy(host);
    return 0;
}

export fn gizmo_gpu_present_egl(self: *producer.Context, host: *const egl.EglHost, width: u32, height: u32, completion: *gl.c.GLsync) u32 {
    completion.* = null;
    egl.requireDevice(self.device) catch |err| return egl.failure(err);
    if (host.context != self.external_context) return egl.failure(error.IncompatibleHostContext);
    if (!self.leased or self.poisoned or host.display != self.device.gpu.display or width == 0 or height == 0)
        return egl.failure(error.IncompatibleHost);
    const current = egl.Current.save();
    defer current.restore();
    const display = host.display orelse return egl.failure(error.NullDisplay);
    display.makeCurrent(host.surface, host.surface, host.context) catch |err| return egl.deviceFailure(self.device, err);
    _ = gl.glad.load(&gl.egl.getProcAddress) catch |err| return egl.failure(err);
    defer gl.glad.unload();
    gl.glad.loss = &self.device.loss;
    egl.checkReset(self.device, self.reset) catch |err| return egl.deviceFailure(self.device, err);
    presentExternal(self, width, height, completion) catch |err| {
        self.poisoned = true;
        return egl.deviceFailure(self.device, err);
    };
    egl.checkReset(self.device, self.reset) catch |err| return egl.deviceFailure(self.device, err);
    return 0;
}
fn presentExternal(self: *producer.Context, width: u32, height: u32, completion: *gl.c.GLsync) !void {
    if (width > std.math.maxInt(gl.c.GLint) or height > std.math.maxInt(gl.c.GLint))
        return error.InvalidSize;
    const frame = self.frame.?.texture;
    var old_read: gl.c.GLint = 0;
    var old_draw: gl.c.GLint = 0;
    gl.glad.context.GetIntegerv.?(gl.c.GL_READ_FRAMEBUFFER_BINDING, &old_read);
    gl.glad.context.GetIntegerv.?(gl.c.GL_DRAW_FRAMEBUFFER_BINDING, &old_draw);
    const srgb = gl.glad.context.IsEnabled.?(gl.c.GL_FRAMEBUFFER_SRGB);
    const scissor = gl.glad.context.IsEnabled.?(gl.c.GL_SCISSOR_TEST);
    defer if (!gl.glad.abandon) {
        gl.glad.context.BindFramebuffer.?(gl.c.GL_READ_FRAMEBUFFER, @intCast(old_read));
        gl.glad.context.BindFramebuffer.?(gl.c.GL_DRAW_FRAMEBUFFER, @intCast(old_draw));
        if (srgb != 0) gl.glad.context.Enable.?(gl.c.GL_FRAMEBUFFER_SRGB);
        if (scissor != 0) gl.glad.context.Enable.?(gl.c.GL_SCISSOR_TEST);
    };
    gl.glad.context.Disable.?(gl.c.GL_FRAMEBUFFER_SRGB);
    gl.glad.context.Disable.?(gl.c.GL_SCISSOR_TEST);
    gl.glad.context.WaitSync.?(frame.fence, 0, gl.c.GL_TIMEOUT_IGNORED);
    self.stats.waits += 1;
    const fbo = try gl.Framebuffer.create();
    defer fbo.destroy();
    const read = try fbo.bind(.read);
    try read.texture2D(.color0, .@"2d", .{ .id = frame.id }, 0);
    gl.glad.context.BindFramebuffer.?(gl.c.GL_DRAW_FRAMEBUFFER, 0);
    try gl.blitFramebuffer(0, 0, @intCast(frame.width), @intCast(frame.height), 0, 0, @intCast(width), @intCast(height), .{ .color_buffer_bit = true }, .nearest);
    try gl.errors.getError();
    completion.* = gl.glad.context.FenceSync.?(gl.c.GL_SYNC_GPU_COMMANDS_COMPLETE, 0) orelse return error.FenceFailed;
    gl.glad.context.Flush.?();
    // Caller checks reset status after restoring host framebuffer state.
}
