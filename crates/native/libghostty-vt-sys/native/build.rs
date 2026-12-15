use std::{
    env,
    path::{Path, PathBuf},
    process::Command,
};

#[path = "build/compile.rs"]
mod compile;
#[path = "build/opengl.rs"]
mod opengl;
#[path = "source.rs"]
mod pinned_source;
#[path = "build/renderer.rs"]
mod renderer;
#[path = "build/staging.rs"]
mod staging;
#[path = "build/terminal.rs"]
mod terminal;
#[path = "build/shell.rs"]
mod shell;

pub fn stage_source(out: &Path, stage: &Path) {
    pinned_source::extract_source(out, stage);
    if cfg!(feature = "osc-context") {
        shell::adapt(stage);
        terminal::enable_context(stage);
    }
}

pub fn build() {
    for name in [
        "ZIG",
        "GHOSTTY_SOURCE_DIR",
        "GHOSTTY_SOURCE_ARCHIVE",
        "GHOSTTY_ZIG_SYSTEM_DIR",
    ] {
        println!("cargo:rerun-if-env-changed={name}");
    }
    let host = env::var("HOST").unwrap();
    assert!(
        host == "x86_64-unknown-linux-gnu" && env::var("TARGET").unwrap() == host,
        "offscreen experiment supports native x86_64 Linux GNU only"
    );
    assert!(
        env::var_os("CARGO_FEATURE_LINK_DYNAMIC").is_none(),
        "offscreen selects its private VT+renderer library; do not also set link-dynamic"
    );
    let zig = env::var_os("ZIG").unwrap_or_else(|| "zig".into());
    let version = pinned_source::run(Command::new(&zig).arg("version"));
    assert!(
        String::from_utf8_lossy(&version)
            .trim()
            .starts_with("0.17."),
        "offscreen requires Zig 0.17.x"
    );
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let stage = out.join("ghostty-gpu-source");
    stage_source(&out, &stage);
    staging::install_bridge(&stage);
    terminal::adapt_snapshot(&stage);
    renderer::adapt(&stage);
    opengl::adapt(&stage);
    compile::link(&zig, &out, &stage);
}
