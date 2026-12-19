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

pub const ImageData = extern struct {
    id: u32,
    number: u32,
    width: u32,
    height: u32,
    channels: u32,
    transient: bool,
    pixels: [*]const u8,
    len: usize,
};

pub fn imageData(shared: *Shared) ImageData {
    const img = shared.source;
    const bytes = img.data.bytes().?;
    return .{
        .id = img.id,
        .number = img.number,
        .width = img.width,
        .height = img.height,
        .channels = if (img.format == .rgb) 3 else 4,
        .transient = img.metadata.transient,
        .pixels = bytes.ptr,
        .len = bytes.len,
    };
}

pub fn importImage(data: *const ImageData) !*Shared {
    if (data.width == 0 or data.height == 0 or data.width > 10000 or data.height > 10000)
        return error.InvalidData;
    if (data.channels != 3 and data.channels != 4) return error.InvalidData;
    const expected = @as(u64, data.width) * data.height * data.channels;
    if (expected > 400 * 1024 * 1024 or expected != data.len) return error.InvalidData;
    const alloc = defaultAllocator(null);
    const shared = try alloc.create(Shared);
    errdefer alloc.destroy(shared);
    shared.* = .{ .source = .{
        .id = data.id,
        .number = data.number,
        .width = data.width,
        .height = data.height,
        .format = if (data.channels == 3) .rgb else .rgba,
        .metadata = .{ .transient = data.transient },
        .data = .{ .complete = try alloc.dupe(u8, data.pixels[0..data.len]) },
    } };
    return shared;
}

pub const Exchange = extern struct {
    pixels: ?*Shared,
    timer: ?*const fn (?*anyopaque, usize) callconv(.c) void,
    context: ?*anyopaque,
    replay: bool,
    share: bool,
    external_only: bool,
    external: bool,
};

// A non-direct command must still go through Ghostty's replacement, placement
// and animation rules. Only its owner may open or unlink the original medium.
pub fn init(exchange: ?*Exchange, io: std.Io, alloc: Allocator, cmd: *const @import("graphics_command.zig").Command, limits: images.LoadingImage.Limits) !images.LoadingImage {
    if (exchange) |slot| {
        if (slot.replay and cmd.transmission().?.medium != .direct) {
            // Queries have no acquired root to replay. Reject every external
            // medium before LoadingImage can open or unlink a host resource.
            if (cmd.control == .query) return error.UnsupportedMedium;
            const t = cmd.transmission().?;
            return .{
                .image = .{ .id = t.image_id, .number = t.image_number },
                .external = true,
                .display = cmd.display(),
                .quiet = cmd.quiet,
                .response = .{
                    .id = t.image_id,
                    .image_number = t.image_number,
                    .placement_id = t.placement_id,
                },
                .temporary_directory = null,
            };
        }
    }
    var loading = try images.LoadingImage.init(io, alloc, cmd, limits);
    loading.external = cmd.transmission().?.medium != .direct;
    return loading;
}

pub fn complete(exchange: ?*Exchange, loading: *images.LoadingImage, alloc: Allocator) !Image {
    const slot = exchange orelse return loading.complete(alloc);
    // Older snapshots omit the acquisition marker on an in-progress load.
    // A supplied root at this exact completion boundary remains authoritative.
    slot.external = loading.external or
        (slot.replay and slot.external_only and slot.pixels != null);
    if (slot.replay and (!slot.external_only or slot.external)) {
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
