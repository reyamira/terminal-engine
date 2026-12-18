//! One completed Kitty transmission, shared only for a synchronous APC turn.
//! A view owns placements, generations and animation state, never a path or fd.
const std = @import("std");
const images = @import("graphics_image.zig");
const Image = images.Image;
const Allocator = std.mem.Allocator;
const defaultAllocator = @import("../lib.zig").alloc.default;
const Terminal = @import("../Terminal.zig");

pub const Shared = struct {
    refs: usize = 1,
    source: Image,

    pub fn release(self: *Shared) void {
        self.refs -= 1;
        if (self.refs == 0) {
            const alloc = defaultAllocator(null);
            self.source.data.deinit(alloc);
            alloc.destroy(self);
        }
    }

    fn acquire(self: *Shared) Image {
        self.refs += 1;
        var img = self.source;
        img.shared_pixels = self;
        return img;
    }
};

// A snapshot carries its own bytes, never pointers. Reunite matching roots
// only after restore, keeping screen-local generations and frame state.
pub fn shareSnapshot(source: *Terminal, dest: *Terminal) void {
    const heap = defaultAllocator(null);
    if (source.gpa().vtable != heap.vtable) return;
    inline for (.{ .primary, .alternate }) |key| {
        if (source.screens.get(key)) |src| {
            if (dest.screens.get(key)) |dst| {
                var it = dst.kitty_images.images.iterator();
                while (it.next()) |entry| {
                    const original = src.kitty_images.images.getPtr(entry.key_ptr.*) orelse continue;
                    const copy = entry.value_ptr;
                    const bytes = original.data.bytes() orelse continue;
                    if (!std.mem.eql(u8, bytes, copy.data.bytes() orelse continue)) continue;
                    const shared = original.shared_pixels orelse blk: {
                        const shared = heap.create(Shared) catch continue;
                        shared.* = .{ .source = original.* };
                        shared.source.animation = null;
                        original.shared_pixels = shared;
                        break :blk shared;
                    };
                    shared.refs += 1;
                    copy.releasePixels(dst.alloc);
                    copy.data = original.data;
                    copy.shared_pixels = shared;
                }
            }
        }
    }
}

pub const Visit = *const fn (*anyopaque, *Shared) callconv(.c) bool;

pub fn duplicates(term: *Terminal, context: *anyopaque, first: Visit) u64 {
    var total: u64 = 0;
    var screens = term.screens.all.iterator();
    while (screens.next()) |entry| {
        var it = entry.value.*.kitty_images.images.iterator();
        while (it.next()) |item| {
            const shared = item.value_ptr.shared_pixels orelse continue;
            if (!first(context, shared)) total += item.value_ptr.data.len();
        }
    }
    return total;
}

pub const Exchange = extern struct {
    pixels: ?*Shared,
    timer: ?*const fn (?*anyopaque, usize) callconv(.c) void,
    context: ?*anyopaque,
    replay: bool,
    share: bool,
};

// A non-direct command must still go through Ghostty's replacement, placement
// and animation rules. Only its owner may open or unlink the original medium.
pub fn init(exchange: ?*Exchange, io: std.Io, alloc: Allocator, cmd: *const @import("graphics_command.zig").Command, limits: images.LoadingImage.Limits) !images.LoadingImage {
    if (exchange) |slot| {
        if (slot.replay and cmd.transmission().?.medium != .direct) {
            if (slot.pixels == null) return error.UnsupportedMedium;
            const t = cmd.transmission().?;
            return .{
                .image = .{ .id = t.image_id, .number = t.image_number },
                .display = cmd.display(),
                .quiet = cmd.quiet,
                .temporary_directory = null,
            };
        }
    }
    return images.LoadingImage.init(io, alloc, cmd, limits);
}

pub fn complete(exchange: ?*Exchange, loading: *images.LoadingImage, alloc: Allocator) !Image {
    const slot = exchange orelse return loading.complete(alloc);
    if (slot.replay) {
        const pixels = slot.pixels orelse return error.InvalidData;
        return pixels.acquire();
    }
    if (slot.timer) |timer| timer(slot.context, 0);
    var img = try loading.complete(alloc);
    if (slot.timer) |timer| timer(slot.context, img.data.len());
    if (!slot.share) return img;
    errdefer img.deinit(alloc);
    // A custom allocator can die with the session. Only retain allocations
    // from the process allocator after the source terminal is destroyed.
    const heap = defaultAllocator(null);
    const pixels = try heap.create(Shared);
    errdefer heap.destroy(pixels);
    if (alloc.vtable != heap.vtable) {
        const copy = try heap.dupe(u8, img.data.bytes().?);
        img.data.deinit(alloc);
        img.data = .{ .complete = copy };
    }
    pixels.* = .{ .source = img };
    slot.pixels = pixels;
    return pixels.acquire();
}
