//! Synchronous offscreen boundary. No app, surface window, or renderer thread.
const std = @import("std");
const renderer = @import("renderer.zig");
const terminal = @import("terminal/main.zig");
pub const xev = @import("xev").Dynamic;
pub const Thread = struct {};
pub const Surface = struct {};
threadlocal var current_io: ?std.Io = null;
pub threadlocal var shared_snapshot: bool = false;
pub threadlocal var share_context: ?*@import("opengl").egl.Surface = null;
// GLAD's EGL entry points are process-global. Publish them once; independent
// thread-affine renderers must not race while rewriting that loader table.
var egl_state = std.atomic.Value(u8).init(0);
pub fn loadEgl() !void {
    while (true) {
        if (egl_state.load(.acquire) == 2) return;
        if (egl_state.cmpxchgStrong(0, 1, .acquire, .monotonic) == null) {
            @import("opengl").egl.load() catch |err| {
                egl_state.store(0, .release);
                return err;
            };
            egl_state.store(2, .release);
            return;
        }
        std.atomic.spinLoopHint();
    }
}
pub fn enter(value: std.Io) void {
    std.debug.assert(current_io == null);
    current_io = value;
}
pub fn leave() void { current_io = null; }
pub fn io() std.Io { return current_io.?; }
/// TinyIo deliberately has no clock. Presentation holds need real monotonic
/// time even while PTY ingestion runs outside a renderer I/O scope.
pub fn monotonic() !std.Io.Timestamp {
    var time: std.c.timespec = undefined;
    if (std.c.clock_gettime(.MONOTONIC, &time) != 0) return error.MonotonicClockFailed;
    return .{ .nanoseconds = @as(i96, time.sec) * std.time.ns_per_s + time.nsec };
}
pub const Notifications = struct {
    redraw: bool = false,
    health: renderer.Health = .healthy,
    scrollbar: terminal.Scrollbar = .zero,
};
pub const surface = struct {
    pub const Message = union(enum) {
        redraw,
        renderer_health: renderer.Health,
        scrollbar: terminal.Scrollbar,
    };
    pub const Mailbox = struct {
        notifications: *Notifications,
        pub fn push(self: Mailbox, message: Message, timeout: union(enum) { instant, forever: void }) usize {
            _ = timeout;
            switch (message) {
                .redraw => self.notifications.redraw = true,
                .renderer_health => |health| self.notifications.health = health,
                .scrollbar => |scrollbar| self.notifications.scrollbar = scrollbar,
            }
            return 1;
        }
    };
};
