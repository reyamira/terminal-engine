const std = @import("std");
const renderer = @import("../renderer.zig");
const gl = @import("opengl");
const alloc = std.heap.page_allocator;

const DisplayOwner = struct { display: *gl.egl.Display, refs: usize = 1, owned: bool };
pub const SharedDevice = struct {
    gpu: *renderer.Device,
    refs: usize,
    id: u64,
    group: u64,
    external_context: ?*gl.egl.Context,
    owner: *DisplayOwner,
    members: std.ArrayList(*gl.egl.Context) = .empty,
    loss: std.atomic.Value(u32) = .init(0),
    next: ?*SharedDevice = null,
};
pub const DeviceState = extern struct { group: u64, generation: u64, loss: u32, external: u32 };
var device_lock = std.atomic.Value(bool).init(false);
var devices: ?*SharedDevice = null;
pub var next_identity = std.atomic.Value(u64).init(2);
fn lockDevice() void {
    while (device_lock.cmpxchgWeak(false, true, .acquire, .monotonic) != null) std.atomic.spinLoopHint();
}
pub fn acquireDevice(external: ?*const EglHost, group: u64) !*SharedDevice {
    lockDevice();
    defer device_lock.store(false, .release);
    const key = if (external != null) group else 1;
    // Reject a retired sharing context even if a newer generation is live.
    if (external) |host| {
        var previous = devices;
        while (previous) |d| : (previous = d.next) {
            if (d.group == key and d.gpu.display == host.display and d.loss.load(.acquire) != 0 and
                std.mem.indexOfScalar(*gl.egl.Context, d.members.items, host.context.?) != null)
                return error.ReplacementHostRequired;
        }
    }
    var cursor = devices;
    while (cursor) |d| : (cursor = d.next) {
        if (d.group != key or (d.external_context != null) != (external != null)) continue;
        if (external) |host| {
            if (d.gpu.display != host.display) continue;
            if (d.loss.load(.acquire) != 0 and std.mem.indexOfScalar(*gl.egl.Context, d.members.items, host.context.?) != null)
                return error.ReplacementHostRequired;
        }
        if (d.loss.load(.acquire) == 0) {
            if (external) |host| {
                if (std.mem.indexOfScalar(*gl.egl.Context, d.members.items, host.context.?) == null)
                    try d.members.append(alloc, host.context.?);
            }
            d.refs += 1;
            return d;
        }
    }
    const d = try alloc.create(SharedDevice);
    errdefer alloc.destroy(d);
    var members: std.ArrayList(*gl.egl.Context) = .empty;
    errdefer members.deinit(alloc);
    if (external) |host| try members.append(alloc, host.context.?);
    const gpu = try renderer.Device.init(alloc, .{ .display = if (external) |host| host.display else null });
    errdefer gpu.deinit(alloc);
    var owner: ?*DisplayOwner = null;
    cursor = devices;
    while (cursor) |old| : (cursor = old.next) {
        if (old.gpu.display == gpu.display) {
            owner = old.owner;
            owner.?.refs += 1;
            // A caller-imported display must never be terminated by us.
            if (external != null) owner.?.owned = false;
            break;
        }
    }
    if (owner == null) {
        owner = try alloc.create(DisplayOwner);
        owner.?.* = .{ .display = gpu.display, .owned = external == null };
    }
    d.* = .{ .gpu = gpu, .refs = 1, .id = next_identity.fetchAdd(1, .monotonic), .group = key, .external_context = if (external) |host| host.context else null, .owner = owner.?, .members = members, .next = devices };
    devices = d;
    return d;
}
pub fn retainDevice(d: *SharedDevice) void {
    lockDevice();
    defer device_lock.store(false, .release);
    d.refs += 1;
}
pub fn releaseDevice(d: *SharedDevice) !void {
    lockDevice();
    defer device_lock.store(false, .release);
    if (d.refs > 1) {
        d.refs -= 1;
        return;
    }
    if (d.owner.refs == 1 and d.owner.owned) {
        if (gl.egl.c.eglTerminate(d.owner.display) != gl.egl.c.EGL_TRUE)
            return gl.egl.mustError();
    }
    var link = &devices;
    while (link.* != d) link = &link.*.?.next;
    link.* = d.next;
    d.owner.refs -= 1;
    if (d.owner.refs == 0) {
        // Termination was checked before releasing the final reference.
        alloc.destroy(d.owner);
    }
    d.gpu.deinit(alloc);
    d.members.deinit(alloc);
    alloc.destroy(d);
}
pub fn deviceState(d: *SharedDevice) DeviceState {
    return .{ .group = d.group, .generation = d.id, .loss = d.loss.load(.acquire), .external = @intFromBool(d.external_context != null) };
}
pub fn requireDevice(d: *SharedDevice) !void {
    if (d.loss.load(.acquire) != 0) return error.DeviceGroupLost;
}
pub fn deviceFailure(d: *SharedDevice, err: anyerror) u32 {
    if (err == error.ContextLost) d.loss.store(2, .release);
    return failure(err);
}
pub const Reset = *const fn () callconv(.c) gl.c.GLenum;
pub fn findReset() !?Reset {
    var extensions = try gl.ext.iterator();
    while (try extensions.next()) |name| {
        if (!std.mem.eql(u8, name, "GL_KHR_robustness") and !std.mem.eql(u8, name, "GL_ARB_robustness")) continue;
        const ptr = gl.egl.getProcAddress("glGetGraphicsResetStatus") orelse
            gl.egl.getProcAddress("glGetGraphicsResetStatusARB") orelse return null;
        return @ptrCast(ptr);
    }
    return null;
}
pub fn checkReset(d: *SharedDevice, reset: ?Reset) !void {
    if (reset) |query| {
        if (query() != 0) {
            d.loss.store(2, .release);
            gl.glad.abandon = true;
            return error.ContextLost;
        }
    }
    gl.errors.getError() catch |err| {
        if (err == error.ContextLost) {
            d.loss.store(2, .release);
            gl.glad.abandon = true;
        }
        return err;
    };
}

pub const EglHost = extern struct { display: ?*gl.egl.Display, context: ?*gl.egl.Context, surface: ?*gl.egl.Surface };
pub const Current = struct {
    display: gl.egl.c.EGLDisplay,
    context: gl.egl.c.EGLContext,
    draw: gl.egl.c.EGLSurface,
    read: gl.egl.c.EGLSurface,
    api: gl.egl.c.EGLenum,
    pub fn save() Current {
        return .{ .display = gl.egl.c.eglGetCurrentDisplay(), .context = gl.egl.c.eglGetCurrentContext(), .draw = gl.egl.c.eglGetCurrentSurface(gl.egl.c.EGL_DRAW), .read = gl.egl.c.eglGetCurrentSurface(gl.egl.c.EGL_READ), .api = gl.egl.c.eglQueryAPI() };
    }
    pub fn restore(self: Current) void {
        // A failed context entry can leave a producer current. Release it
        // before switching client APIs when the caller had no context.
        if (self.display == null) {
            if (gl.egl.c.eglGetCurrentDisplay()) |display| {
                if (gl.egl.c.eglMakeCurrent(display, null, null, null) != gl.egl.c.EGL_TRUE)
                    std.log.err("failed to release producer EGL context: {s}", .{@errorName(gl.egl.mustError())});
            }
            _ = gl.egl.c.eglBindAPI(self.api);
            return;
        }
        _ = gl.egl.c.eglBindAPI(self.api);
        if (gl.egl.c.eglMakeCurrent(self.display, self.draw, self.read, self.context) != gl.egl.c.EGL_TRUE)
            std.log.err("failed to restore host EGL context: {s}", .{@errorName(gl.egl.mustError())});
    }
};
pub threadlocal var last_error: [:0]const u8 = "none";
pub threadlocal var last_error_kind: u32 = 0;
export fn gizmo_gpu_error_kind() u32 {
    return last_error_kind;
}
export fn gizmo_gpu_error() [*:0]const u8 {
    return last_error.ptr;
}
pub fn failure(err: anyerror) u32 {
    last_error = @errorName(err);
    last_error_kind = switch (err) {
        error.ContextLost, error.DeviceGroupLost, error.ReplacementHostRequired => 1,
        error.Poisoned, error.CleanupPending, error.FenceFailed => 2,
        error.OutOfMemory, error.BadAlloc => 3,
        error.NonuniformDpiUnsupported, error.FontNotFound => 4,
        error.InvalidSize, error.InvalidFontSize, error.InvalidDpi, error.InvalidColor, error.InvalidAppearance, error.NullDisplay, error.NullTerminal, error.NullSnapshot, error.IncompatibleHost, error.IncompatibleHostContext => 5,
        error.DpiNotRepresentable, error.FontSizeNotRepresentable, error.RenderSizeExceedsDeviceLimits, error.Overflow => 6,
        error.NoFrame => 7,
        error.IncompatibleDeviceGeneration, error.IncompatibleFrame, error.WrongSearchTerminal => 8,
        else => 0,
    };
    std.log.err("Ghostty GPU adapter: {s}", .{@errorName(err)});
    return 1;
}

pub fn createSharedContext(device: *SharedDevice, share: *gl.egl.Context) !*gl.egl.Context {
    try gl.egl.bindApi(gl.egl.c.EGL_OPENGL_API);
    return gl.egl.Context.create(device.gpu.display, device.gpu.config, @ptrCast(share), &.{
        gl.egl.c.EGL_CONTEXT_MAJOR_VERSION,       4,                                            gl.egl.c.EGL_CONTEXT_MINOR_VERSION, 3,
        gl.egl.c.EGL_CONTEXT_OPENGL_PROFILE_MASK, gl.egl.c.EGL_CONTEXT_OPENGL_CORE_PROFILE_BIT,
    });
}
