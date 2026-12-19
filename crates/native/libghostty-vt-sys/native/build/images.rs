//! Keep Ghostty's parser, transfer validation, eviction and placement logic.
//! Intercept only pixel acquisition and the native writes to decoded roots.
use super::staging::replace;
use std::{fs, path::Path};

pub(super) fn adapt(stage: &Path) {
    const IMAGE: &str = "src/terminal/kitty/graphics_image.zig";
    const EXEC: &str = "src/terminal/kitty/graphics_exec.zig";
    const STORE: &str = "src/terminal/kitty/graphics_storage.zig";
    fs::write(
        stage.join("src/terminal/kitty/image_exchange.zig"),
        include_str!("../image_exchange.zig"),
    )
    .unwrap();
    replace(
        stage,
        "src/terminal/Terminal.zig",
        "screens: ScreenSet,",
        "screens: ScreenSet,\nimage_exchange: ?*@import(\"kitty/image_exchange.zig\").Exchange = null,",
    );
    replace(
        stage,
        "src/terminal/c/terminal.zig",
        "pub const Terminal = ?*TerminalWrapper;",
        r#"pub const Terminal = ?*TerminalWrapper;
const exchange = @import("../kitty/image_exchange.zig");
export fn terminal_engine_set_exchange(term: Terminal, slot: ?*exchange.Exchange) void {
    term.?.terminal.image_exchange = slot;
}
export fn terminal_engine_release_image(pixels: *exchange.Shared) void {
    pixels.release();
}
export fn terminal_engine_image_data(pixels: *exchange.Shared, data: *exchange.ImageData) void {
    data.* = exchange.imageData(pixels);
}
export fn terminal_engine_import_image(data: *const exchange.ImageData) ?*exchange.Shared {
    return exchange.importImage(data) catch null;
}
export fn terminal_engine_share_snapshot(source: Terminal, dest: Terminal) void {
    exchange.shareSnapshot(source.?.terminal, dest.?.terminal);
}
export fn terminal_engine_duplicate_pixels(term: Terminal, ctx: *anyopaque, first: exchange.Visit) u64 {
    return exchange.duplicates(term.?.terminal, ctx, first);
}"#,
    );
    replace(
        stage,
        IMAGE,
        "pub const LoadingImage = struct {",
        "pub const LoadingImage = struct {\n    external: bool = false,",
    );
    replace(
        stage,
        IMAGE,
        "animation: ?*animation.Animation = null,",
        r#"animation: ?*animation.Animation = null,
    shared_pixels: ?*@import("image_exchange.zig").Shared = null,

    pub fn releasePixels(self: *Image, alloc: Allocator) void {
        if (self.shared_pixels) |pixels| {
            pixels.release();
            self.shared_pixels = null;
        } else self.data.deinit(alloc);
    }

    // Animation edits may mutate the root frame in place. An independent
    // view must never see another terminal's edit or blend it a second time.
    pub fn writableRoot(self: *Image, alloc: Allocator) !void {
        const pixels = self.shared_pixels orelse return;
        const copy = try alloc.dupe(u8, self.data.bytes().?);
        pixels.release();
        self.shared_pixels = null;
        self.data = .{ .complete = copy };
    }
"#,
    );
    replace(
        stage,
        IMAGE,
        "self.data.deinit(alloc);\n        if (self.animation)",
        "self.releasePixels(alloc);\n        if (self.animation)",
    );
    replace(
        stage,
        IMAGE,
        "var copy = self.*;\n        if (copy.data == .complete)",
        "var copy = self.*;\n        copy.shared_pixels = null;\n        if (copy.data == .complete)",
    );
    for suffix in ["\n        img.data =", "\n            const promoted"] {
        replace(
            stage,
            STORE,
            &format!("img.data.deinit(alloc);{suffix}"),
            &format!("img.releasePixels(alloc);{suffix}"),
        );
    }
    replace(
        stage,
        EXEC,
        "const Image = image.Image;",
        "const Image = image.Image;\nconst exchange = @import(\"image_exchange.zig\");",
    );
    replace(
        stage,
        EXEC,
        "break :loading try .init(io, alloc, cmd, storage.image_limits);",
        "break :loading try exchange.init(terminal.image_exchange, io, alloc, cmd, storage.image_limits);",
    );
    replace(
        stage,
        EXEC,
        "var loading = LoadingImage.init(\n        io,",
        "var loading = exchange.init(terminal.image_exchange,\n        io,",
    );
    replace(
        stage,
        EXEC,
        "var loading = LoadingImage.init(io, alloc, cmd, storage.image_limits)",
        "var loading = exchange.init(terminal.image_exchange, io, alloc, cmd, storage.image_limits)",
    );
    replace(
        stage,
        EXEC,
        "var img = try loading.complete(alloc);",
        "var img = try exchange.complete(terminal.image_exchange, &loading, alloc);",
    );
    replace(
        stage,
        EXEC,
        "var frame_img = loading.complete(alloc)",
        "var frame_img = exchange.complete(terminal.image_exchange, loading, alloc)",
    );
    replace(
        stage,
        EXEC,
        "frame_img.data.deinit(alloc);",
        "frame_img.releasePixels(alloc);",
    );
    for (dest, start) in [
        ("number", "const dst = @constCast(img.frameData(number)"),
        (
            "c.dest_frame",
            "const src = img.frameData(c.source_frame).?;",
        ),
    ] {
        replace(
            stage,
            EXEC,
            start,
            &format!(
                "if ({dest} == 1) img.writableRoot(alloc) catch |err| {{ encodeError(&result, err); return result; }};\n        {start}"
            ),
        );
    }
}
