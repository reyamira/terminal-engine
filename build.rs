use std::{env, fs, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if env::var_os("CARGO_FEATURE_PTY").is_none() {
        return;
    }
    println!("cargo:rerun-if-changed=resources/ghostty/terminfo/ghostty.terminfo");
    println!("cargo:rerun-if-env-changed=TIC");
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo OUT_DIR"));
    let database = out.join("terminfo");
    if database.exists() {
        fs::remove_dir_all(&database).expect("remove previous private terminfo database");
    }
    fs::create_dir(&database).expect("create private terminfo output directory");
    let tic = env::var_os("TIC").unwrap_or_else(|| "tic".into());
    // Match Ghostty's own GhosttyResources.zig: extended capabilities are required.
    let compiled = Command::new(tic)
        .args(["-x", "-o"])
        .arg(&database)
        .arg("resources/ghostty/terminfo/ghostty.terminfo")
        .output();
    let data = match compiled {
        Ok(output) if output.status.success() => ["x/xterm-ghostty", "78/xterm-ghostty"]
            .iter()
            .find_map(|path| fs::read(database.join(path)).ok())
            .filter(|bytes| {
                bytes.len() >= 12 && matches!(&bytes[..2], [0x1a, 0x01] | [0x1e, 0x02])
            }),
        _ => None,
    };
    if data.is_none() {
        println!(
            "cargo:warning=Ghostty terminfo unavailable; PTYs will use xterm-256color. Install ncurses tic and rebuild, or set TIC to its path."
        );
    }
    // An empty embedded database deliberately selects the compatible fallback.
    fs::write(out.join("ghostty.terminfo.bin"), data.unwrap_or_default())
        .expect("write embedded private terminfo entry");
}
