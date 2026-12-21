use super::staging::replace;
use std::path::Path;

/// Upstream excludes Kitty graphics from every freestanding target because it
/// assumes images need OS timestamps. The pinned storage orders images with a
/// counter, and callers supply animation time, so a Wasm host needs no clock.
pub(super) fn enable_images(stage: &Path) {
    replace(
        stage,
        "src/terminal/build_options.zig",
        "if (target.os.tag == .freestanding) return false;",
        "if (target.os.tag == .freestanding and !target.cpu.arch.isWasm()) return false;",
    );
    // Without an OS there are no paths to open. Shared memory already compiles
    // to this error without libc; make both file media do the same.
    let buffer = "const abs_buf = try alloc.alloc(u8, std.Io.Dir.max_path_bytes);";
    replace(
        stage,
        "src/terminal/kitty/graphics_image.zig",
        buffer,
        &format!(
            "if (comptime builtin.target.os.tag == .freestanding) return error.UnsupportedMedium;\n        {buffer}"
        ),
    );
}
