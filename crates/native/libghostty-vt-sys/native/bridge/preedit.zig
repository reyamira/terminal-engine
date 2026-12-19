const std = @import("std");
const terminal = @import("../terminal/main.zig");
const unicode = @import("../unicode/main.zig");
const Allocator = std.mem.Allocator;
const Preedit = @This();

// The upstream preedit stores one scalar per cell. Keep the same range policy,
// but give its normal terminal shaper complete graphemes and their cell widths.
text: []const u21 = &.{},
codepoints: []const Codepoint = &.{},

pub const Codepoint = struct {
    codepoint: u21,
    wide: bool = false,
    offset: usize = 0,
    len: usize = 0,
};

pub fn init(alloc: Allocator, text: []const u8) !Preedit {
    const view = try std.unicode.Utf8View.init(text);
    var scalars: std.ArrayList(u21) = .empty;
    defer scalars.deinit(alloc);
    var it = view.iterator();
    while (it.nextCodepoint()) |cp| {
        // Preedit is a single-line overlay, never terminal input. Ghostty's
        // grapheme API requires callers to exclude C0/C1 controls.
        if (cp < 0x20 or (cp >= 0x7f and cp <= 0x9f)) continue;
        try scalars.append(alloc, cp);
    }
    var clusters: std.ArrayList(Codepoint) = .empty;
    defer clusters.deinit(alloc);
    var offset: usize = 0;
    while (offset < scalars.items.len) {
        const cluster = unicode.graphemeWidth(u21, scalars.items[offset..]);
        if (cluster.width != 0) try clusters.append(alloc, .{
            .codepoint = scalars.items[offset],
            .wide = cluster.width == 2,
            .offset = offset + 1,
            .len = cluster.len - 1,
        });
        offset += cluster.len;
    }
    const owned = try scalars.toOwnedSlice(alloc);
    errdefer alloc.free(owned);
    return .{ .text = owned, .codepoints = try clusters.toOwnedSlice(alloc) };
}

pub fn deinit(self: *const Preedit, alloc: Allocator) void {
    alloc.free(self.text);
    alloc.free(self.codepoints);
}

pub fn clone(self: *const Preedit, alloc: Allocator) !Preedit {
    const text = try alloc.dupe(u21, self.text);
    errdefer alloc.free(text);
    return .{ .text = text, .codepoints = try alloc.dupe(Codepoint, self.codepoints) };
}

pub fn width(self: *const Preedit) usize {
    var result: usize = 0;
    for (self.codepoints) |cp| result += if (cp.wide) @as(usize, 2) else 1;
    return result;
}

pub fn range(self: *const Preedit, start: terminal.size.CellCountInt, max: terminal.size.CellCountInt) ?struct {
    start: terminal.size.CellCountInt,
    end: terminal.size.CellCountInt,
    cp_offset: usize,
} {
    const available = @as(usize, max) - start + 1;
    var w: usize = 0;
    var offset = self.codepoints.len;
    while (offset > 0) {
        const cp = self.codepoints[offset - 1];
        const next = w + @as(usize, if (cp.wide) 2 else 1);
        // A wide cluster cannot fit a one-column viewport. Never split it.
        if (next > @as(usize, max) + 1) break;
        w = next;
        offset -= 1;
        if (w > available) break;
    }
    if (w == 0) return null;
    const end = @min(@as(usize, start) + w - 1, max);
    return .{ .start = @intCast(end + 1 - w), .end = @intCast(end), .cp_offset = offset };
}
