// Regenerate from these unmodified Ghostty 58deb5fb terminfo modules with Zig 0.17.x:
// zig run generate.zig > ghostty.terminfo
const std = @import("std");
const ghostty = @import("ghostty.zig");

pub fn main(init: std.process.Init) !void {
    var buffer: [16384]u8 = undefined;
    var output = std.Io.File.stdout().writer(init.io, &buffer);
    try ghostty.ghostty.encode(&output.interface);
    try output.interface.flush();
}
