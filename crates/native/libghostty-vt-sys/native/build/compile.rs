use super::pinned_source;
use std::{
    env,
    ffi::OsStr,
    path::{Path, PathBuf},
    process::Command,
};

pub(super) fn link(zig: &OsStr, out: &Path, stage: &Path) {
    let prefix = out.join("gpu-native");
    let mut build = Command::new(zig);
    build
        .current_dir(stage)
        .args([
            "build",
            "-Doptimize=safe",
            "-Demit-lib-vt=true",
            "-Demit-exe=false",
            "-Dapp-runtime=none",
            "-Dversion-string=1.4.1-dev",
            "-Dlib-version-string=1.1.0",
            "-fsys=freetype",
            "-fsys=harfbuzz",
            "-fsys=fontconfig",
        ])
        .arg("--prefix")
        .arg(&prefix)
        .arg("--cache-dir")
        .arg(out.join("gpu-zig-cache"))
        .env(
            "ZIG_GLOBAL_CACHE_DIR",
            pinned_source::global_cache_dir(out, "gpu-zig-global-cache"),
        );
    if let Some(dir) = env::var_os("GHOSTTY_ZIG_SYSTEM_DIR") {
        let dir = PathBuf::from(dir);
        assert!(
            dir.is_dir(),
            "GHOSTTY_ZIG_SYSTEM_DIR must name an existing directory"
        );
        // --system also switches library integrations to system mode. The
        // renderer links these two pinned artifacts directly, not via pkg-config.
        build
            .arg("--system")
            .arg(dir)
            .args(["-fno-sys=oniguruma", "-fno-sys=spirv-cross"]);
    }
    pinned_source::run(&mut build);
    println!(
        "cargo:rustc-link-search=native={}",
        prefix.join("lib").display()
    );
    println!("cargo:rustc-link-lib=dylib=ghostty-vt");
    println!(
        "cargo:rustc-env=LIBGHOSTTY_VT_SYS_INCLUDE_DIR={}",
        stage.join("include").display()
    );
}
