use sha2::{Digest, Sha256};
use std::{env, fs, io::Read, path::PathBuf, process::Command};

const REV: &str = "2956580a62e1b3fd68b276cb6b35488bdfe41586";
const SHA: &str = "2a681f1d2315d5a208d517147512d80693ac7f6b249e388a4b538850c3ac06a5";

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let cache = root.join("../../../../../target/sources/sugarloaf-2956580.tar.gz");
    fs::create_dir_all(cache.parent().unwrap()).unwrap();
    if !cache.exists() {
        let temporary = cache.with_extension("download");
        let status = Command::new("curl")
            .args(["--fail", "--location", "--silent", "--show-error"])
            .arg(format!(
                "https://codeload.github.com/raphamorim/rio/tar.gz/{REV}"
            ))
            .arg("--output")
            .arg(&temporary)
            .status()
            .expect("curl is required to fetch Sugarloaf");
        assert!(status.success(), "Sugarloaf source download failed");
        fs::rename(temporary, &cache).unwrap();
    }
    let bytes = fs::read(&cache).unwrap();
    assert_eq!(
        format!("{:x}", Sha256::digest(&bytes)),
        SHA,
        "Sugarloaf source checksum mismatch"
    );
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let sources = [
        "grid/atlas.rs",
        "grid/cell.rs",
        "grid/cpu.rs",
        "grid/webgpu.rs",
        "grid/shaders/grid.wgsl",
        "renderer/image_cache/atlas.rs",
        "premul.rs",
    ];
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(&bytes[..]));
    for entry in archive.entries().unwrap() {
        let mut entry = entry.unwrap();
        let path = entry.path().unwrap().to_string_lossy().into_owned();
        let Some(relative) = path.strip_prefix(&format!("rio-{REV}/sugarloaf/src/")) else {
            continue;
        };
        if !sources.contains(&relative) {
            continue;
        }
        let destination = out.join(relative);
        fs::create_dir_all(destination.parent().unwrap()).unwrap();
        if relative == "grid/webgpu.rs" {
            let mut source = String::new();
            entry.read_to_string(&mut source).unwrap();
            let source = source.replace("use crate::context::webgpu::WgpuContext;\n", "")
                .replace("pub fn new(ctx: &WgpuContext<'_>, cols: u32, rows: u32) -> Self {\n        let device = ctx.device.clone();\n        let queue = ctx.queue.clone();", "pub fn new(device: wgpu::Device, queue: wgpu::Queue, format: wgpu::TextureFormat, cols: u32, rows: u32) -> Self {")
                .replace("ctx.format", "format")
                .replace("        self.queue\n            .write_buffer(&self.uniform_buffer, 0, bytemuck::bytes_of(uniforms));", "        self.prepare(uniforms);")
                .replace("    pub fn render_bg(\n", "    pub fn prepare(&self, uniforms: &GridUniforms) {\n        self.queue.write_buffer(&self.uniform_buffer, 0, bytemuck::bytes_of(uniforms));\n    }\n\n    pub fn render_bg(\n");
            assert!(!source.contains("WgpuContext"));
            fs::write(destination, source).unwrap();
        } else {
            entry.unpack(destination).unwrap();
        }
    }
    let path = |file: &str| format!("{:?}", out.join(file));
    fs::write(out.join("modules.rs"), format!(
        "pub mod grid {{ #[path={}] pub mod atlas; #[path={}] pub mod cell; #[path={}] pub mod cpu; #[path={}] pub mod webgpu; }}\npub mod renderer {{ pub mod image_cache {{ #[path={}] pub mod atlas; }} }}\n#[path={}] mod premul;\n",
        path(sources[0]), path(sources[1]), path(sources[2]), path(sources[3]), path(sources[5]), path(sources[6])
    )).unwrap();
}
