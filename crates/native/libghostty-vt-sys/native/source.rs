//! Package-local source acquisition; never imports an application build script.
use std::{
    env, fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use sha2::{Digest, Sha256};

use crate::inputs::{ARCHIVE_SHA256, GHOSTTY_COMMIT as COMMIT, ZIG_VERSION};

pub fn zig() -> std::ffi::OsString {
    let zig = env::var_os("ZIG").unwrap_or_else(|| "zig".into());
    let version = run(Command::new(&zig).arg("version"));
    assert_eq!(
        std::str::from_utf8(&version)
            .expect("Zig version UTF-8")
            .trim(),
        ZIG_VERSION,
        "native source builds require pinned Zig {ZIG_VERSION}; select it with ZIG"
    );
    zig
}

pub fn global_cache_dir(out: &Path, fallback: &str) -> PathBuf {
    let Some(path) = env::var_os("ZIG_GLOBAL_CACHE_DIR") else {
        return out.join(fallback);
    };
    assert!(
        !path.is_empty(),
        "ZIG_GLOBAL_CACHE_DIR must not be empty when set"
    );
    // Zig runs inside the private source tree, not Cargo's package directory.
    // Resolve relative overrides before changing the child process directory.
    std::path::absolute(Path::new(&path)).expect("resolve ZIG_GLOBAL_CACHE_DIR")
}

pub fn run(command: &mut Command) -> Vec<u8> {
    let output = command
        .output()
        .unwrap_or_else(|error| panic!("cannot run {command:?}: {error}"));
    assert!(
        output.status.success(),
        "command failed: {command:?}\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

pub fn extract_source(out: &Path, stage: &Path) {
    if stage.exists() {
        fs::remove_dir_all(stage).expect("remove previous private staging tree");
    }
    fs::create_dir_all(stage).expect("create private source staging directory");
    if let Some(source) = env::var_os("GHOSTTY_SOURCE_DIR") {
        let source = PathBuf::from(source)
            .canonicalize()
            .expect("resolve GHOSTTY_SOURCE_DIR");
        println!("cargo:rerun-if-changed={}", source.display());
        let top = run(Command::new("git")
            .arg("-C")
            .arg(&source)
            .args(["rev-parse", "--show-toplevel"]));
        assert_eq!(
            Path::new(std::str::from_utf8(&top).expect("Git root UTF-8").trim())
                .canonicalize()
                .unwrap(),
            source,
            "GHOSTTY_SOURCE_DIR must name the Git repository root"
        );
        let object = run(Command::new("git")
            .arg("-C")
            .arg(&source)
            .args(["cat-file", "commit", COMMIT]));
        let mut hash = Command::new("git")
            .arg("-C")
            .arg(&source)
            .args(["hash-object", "-t", "commit", "--stdin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("verify Git commit object");
        hash.stdin
            .take()
            .unwrap()
            .write_all(&object)
            .expect("hash Git commit object");
        let hash = hash.wait_with_output().expect("read Git object hash");
        assert!(
            hash.status.success() && String::from_utf8_lossy(&hash.stdout).trim() == COMMIT,
            "GHOSTTY_SOURCE_DIR does not contain the verified pinned commit"
        );
        let archive = out.join("ghostty-git.tar");
        run(Command::new("git")
            .arg("-C")
            .arg(source)
            .args(["archive", "--format=tar", "--output"])
            .arg(&archive)
            .arg(COMMIT));
        run(Command::new("tar")
            .arg("-xf")
            .arg(&archive)
            .arg("-C")
            .arg(stage));
        fs::remove_file(archive).expect("remove temporary Git archive");
    } else {
        let archive = if let Some(path) = env::var_os("GHOSTTY_SOURCE_ARCHIVE") {
            let archive = PathBuf::from(path);
            println!("cargo:rerun-if-changed={}", archive.display());
            archive
                .canonicalize()
                .expect("resolve GHOSTTY_SOURCE_ARCHIVE")
        } else {
            let cache = env::var_os("TE_GHOSTTY_ARCHIVE_CACHE").map(PathBuf::from);
            let dir = cache.as_deref().unwrap_or(out);
            fs::create_dir_all(dir).expect("create Ghostty archive cache");
            let archive = dir.join(format!("ghostty-{COMMIT}.tar.gz"));
            // Concurrent release products can request the same pin. Publish
            // only a verified file, with an atomic rename on the same volume.
            let _lock = if cache.is_some() && !archive.exists() {
                let lock = fs::File::create(dir.join("download.lock")).expect("open download lock");
                lock.lock().expect("lock Ghostty archive cache");
                Some(lock)
            } else {
                None
            };
            if !archive.exists() {
                let partial = dir.join("ghostty-download.tar.gz");
                // A stalled attempt ends after 20 seconds, so a retry can use a new connection.
                run(Command::new("curl")
                    .args(["--fail", "--location", "--retry", "2"])
                    .args(["--retry-max-time", "120", "--connect-timeout", "15"])
                    .args(["--speed-limit", "10240", "--speed-time", "20"])
                    .args(["--max-time", "300"])
                    .arg(format!(
                        "https://codeload.github.com/ghostty-org/ghostty/tar.gz/{COMMIT}"
                    ))
                    .arg("--output")
                    .arg(&partial));
                // Keep only a verified archive. A later build could not replace a damaged one.
                verify_archive(&partial);
                fs::rename(partial, &archive).expect("store downloaded source archive");
            }
            archive
        };
        verify_archive(&archive);
        run(Command::new("tar")
            .arg("-xzf")
            .arg(archive)
            .arg("--strip-components=1")
            .arg("-C")
            .arg(stage));
    }
}

fn verify_archive(path: &Path) {
    let mut source = fs::File::open(path).unwrap_or_else(|error| {
        panic!(
            "cannot open Ghostty source archive {}: {error}",
            path.display()
        )
    });
    let mut digest = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    loop {
        let count = source
            .read(&mut buffer)
            .expect("read Ghostty source archive");
        if count == 0 {
            break;
        }
        digest.update(&buffer[..count]);
    }
    let expected: [u8; 32] =
        std::array::from_fn(|i| u8::from_str_radix(&ARCHIVE_SHA256[2 * i..2 * i + 2], 16).unwrap());
    assert_eq!(
        digest.finalize().as_slice(),
        expected,
        "Ghostty source archive checksum mismatch: {}",
        path.display()
    );
}
