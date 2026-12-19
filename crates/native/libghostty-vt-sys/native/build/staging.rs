use std::{fs, path::Path};

pub(super) fn replace(stage: &Path, path: &str, old: &str, new: &str) {
    let path = stage.join(path);
    let source = fs::read_to_string(&path).expect("read pinned native source");
    assert_eq!(
        source.matches(old).count(),
        1,
        "native adapter no longer matches {}",
        path.display()
    );
    fs::write(path, source.replacen(old, new, 1)).expect("adapt private staged source");
}

pub(super) fn install_bridge(stage: &Path) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("native");
    fs::copy(root.join("build.zig"), stage.join("build.zig")).unwrap();
    fs::copy(
        root.join("runtime.zig"),
        stage.join("src/gizmo_runtime.zig"),
    )
    .unwrap();
    fs::copy(root.join("bridge.zig"), stage.join("src/gizmo_gpu.zig")).unwrap();
    let bridge = stage.join("src/gizmo_gpu");
    fs::create_dir_all(&bridge).unwrap();
    for name in [
        "device.zig",
        "context.zig",
        "render.zig",
        "preedit.zig",
        "presentation.zig",
        "dmabuf.zig",
    ] {
        fs::copy(root.join("bridge").join(name), bridge.join(name)).unwrap();
    }
    fs::copy(root.join("dmabuf.c"), stage.join("src/gizmo_dmabuf.c")).unwrap();
    fs::copy(
        root.join("snapshot.zig"),
        stage.join("src/gizmo_snapshot.zig"),
    )
    .unwrap();
    let path = stage.join("src/lib_vt.zig");
    let mut source = fs::read_to_string(&path).unwrap();
    source.push_str("\ncomptime { _ = @import(\"gizmo_gpu.zig\"); }\n");
    fs::write(path, source).unwrap();
}
