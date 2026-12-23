use std::{
    env,
    path::{Path, PathBuf},
};

#[path = "build/compile.rs"]
mod compile;
#[path = "build/images.rs"]
mod images;
#[path = "build/opengl.rs"]
mod opengl;
#[path = "source.rs"]
mod pinned_source;
#[path = "build/privacy.rs"]
mod privacy;
#[path = "build/renderer.rs"]
mod renderer;
#[path = "build/shell.rs"]
mod shell;
#[path = "build/staging.rs"]
mod staging;
#[path = "build/terminal.rs"]
mod terminal;
#[path = "build/wasm.rs"]
mod wasm;

pub use pinned_source::{global_cache_dir, zig};

pub fn stage_source(out: &Path, stage: &Path) {
    pinned_source::extract_source(out, stage);
    if env::var_os("TE_PRIVATE_BUILD").is_some() {
        privacy::adapt(stage);
    }
    if cfg!(feature = "kitty-graphics") && env::var("TARGET").unwrap().starts_with("wasm") {
        wasm::enable_images(stage);
    }
    if cfg!(feature = "osc-context") {
        shell::adapt(stage);
        terminal::enable_context(stage);
        if cfg!(feature = "kitty-graphics") {
            images::adapt(stage);
        }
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
    let zig = zig();
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let stage = out.join("ghostty-gpu-source");
    stage_source(&out, &stage);
    staging::install_bridge(&stage);
    terminal::adapt_snapshot(&stage);
    renderer::adapt(&stage);
    opengl::adapt(&stage);
    compile::link(&zig, &out, &stage);
}
