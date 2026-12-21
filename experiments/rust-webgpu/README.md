# Rust-owned WebGPU prototype

This experiment runs the native `wgpu` and `glyphon` renderer in a browser. It is not a supported API.
Rust creates the `GPUDevice`. JavaScript receives it through `Device::as_webgpu()` and draws on the same canvas.

## Build and check

Use the WASM tools from `docs/client-interfaces.md`, plus `pyftsubset` from fontTools.
Put these subsets in `target/experiment-fonts`. The check does not include fonts:

- `mono-regular.ttf` and `mono-bold.ttf`: Noto Sans Mono, Latin, Greek, Cyrillic, arrows and box drawing.
- `jp.otf`: Noto Sans Mono CJK JP Regular, all 6,879 JIS X 0208 characters.

```sh
export CARGO_TARGET_DIR=$PWD/target/graphics
cargo build --release --target wasm32-unknown-unknown --manifest-path experiments/rust-webgpu/Cargo.toml
target/wasm-bindgen-0.2.130/bin/wasm-bindgen --target web --out-dir experiments/rust-webgpu/pkg \
  --out-name rust_webgpu target/graphics/wasm32-unknown-unknown/release/terminal_engine_rust_webgpu.wasm
crates/wasm/build.sh
node experiments/rust-webgpu/check.mjs
```

## One device, separate encoders

`wgpu` exposes its device, queue, textures and views, but not its `GPUCommandEncoder`.
At each composition stage, Rust submits its work so far. JavaScript then submits its own encoder on the same queue.
Queue order makes the result correct. The callback must submit before it returns, and it cannot join a Rust render pass.
A composed frame therefore has at least five submissions and redraws every row.
