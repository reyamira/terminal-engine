use super::staging::replace;
use std::{fs, path::Path};

/// Apply publication-only settings to the private copy of the pinned build.
pub(super) fn adapt(stage: &Path) {
    fs::write(
        stage.join("src/build/ArtifactPrivacy.zig"),
        include_str!("../artifact-privacy.zig"),
    )
    .expect("stage native artifact privacy settings");
    replace(
        stage,
        "build.zig",
        "pub fn build(b: *std.Build) !void {",
        "pub fn build(b: *std.Build) !void {\n    defer @import(\"src/build/ArtifactPrivacy.zig\").apply(b);",
    );
}
