# Runnable examples

Start from the repository root. Each example uses the public engine API.
The window example is a separate workspace. It does not add window dependencies to the library.

Use the repository's native build prerequisites from [development](development.md).
For this checkout's prepared native sources, set:

```sh
export CARGO_TARGET_DIR="$PWD/target/graphics"
export GHOSTTY_SOURCE_ARCHIVE="$PWD/target/sources/ghostty.tar.gz"
export GHOSTTY_ZIG_SYSTEM_DIR="$PWD/target/sources/deps"
export PYTHONDONTWRITEBYTECODE=1
```

Omit the two `GHOSTTY_*` variables if you use the normal source download path.

## Choose a path

| Goal | Example | What runs |
| --- | --- | --- |
| Minimal interactive terminal | `interactive` | One real PTY inside your current terminal |
| Graphical GPU terminal | `examples/gpu-terminal` | One real PTY in a winit window, with GPU-only presentation |
| Headless automation | `execute`, then `workflow` | Bounded commands and dependency-driven PTY input |
| Recording and replay | `recording`, then `replay` | Bounded capture, JSON round trip, seeking, independent views, and snapshots |
| Structured intelligence | `intelligence` | Source-labelled program reports and shell command boundaries |
| CPU screenshot | `headless` | A PNG with styled text, selection, and a Kitty image |
| Native EGL integration | `gpu` | Offscreen texture presentation and explicit diagnostic readback |

## Minimal interactive terminal

```sh
cargo run --release --locked -p terminal-engine --example interactive
```

Run this command in a terminal, not with redirected stdin or stdout.
Type `exit` or press Ctrl-D to close the child shell.
The host restores raw mode, the alternate screen, and cursor visibility on normal exit or a returned error.
SIGKILL and other abrupt process termination cannot run cleanup.

To select a literal program and its arguments:

```sh
cargo run --release --locked -p terminal-engine --example interactive -- /bin/sh
```

The example uses startup geometry only. It forwards raw keyboard bytes and redraws the engine's VT screen.
It is a small Unix host example, not a complete terminal application.
Use the window example for live resizing and engine keyboard encoding.
`live` remains a noninteractive PTY lifecycle check, including nonzero exit and final-output drainage.

## Graphical GPU terminal

```sh
cargo run --release --locked --manifest-path examples/gpu-terminal/Cargo.toml
```

The host requires an X11 or Wayland display on Linux and a supported wgpu adapter.
It prints the selected adapter to stderr. A CPU adapter is not proof of physical GPU execution.
The example also uses installed monospace fonts.

To select a literal command:

```sh
cargo run --release --locked --manifest-path examples/gpu-terminal/Cargo.toml -- /bin/sh
```

The host owns the window, device, queue, event loop, and surface.
The engine owns terminal state, the PTY, keyboard encoding, and retained rendering.
PTY notifications wake the window loop. Native and renderer deadlines control animation; no frame-polling timer runs.
Presentation stays on the GPU. The host performs no pixel readback.
Resizing uses whole-cell surface geometry. A compositor can scale the surface if it ignores resize increments.
The window closes after child exit and final output drainage. Closing the window also closes the owned PTY.

This example supports normal keyboard input, common navigation and function keys, focus reports, and IME text.
It does not provide tabs, menus, clipboard integration, selection, mouse reporting, or scrollback controls.
Those are host-product features, not requirements of this example.

## Headless automation

```sh
cargo run --release --locked -p terminal-engine --features automation --example execute
cargo run --release --locked -p terminal-engine --features automation --example workflow
```

`execute` runs a literal `printf` command with a timeout and output limit.
It checks command success and truncation separately. Printed output escapes control characters.
`workflow` waits for two PTYs to drain before sending input to a third PTY.
It checks the receiver's actual process exit after the workflow succeeds.
Neither command requires a display.

## Recording and replay

```sh
cargo run --release --locked -p terminal-engine --features recording --example recording
cargo run --release --locked -p terminal-engine --example replay
```

`recording` captures synthetic terminal output and a resize under explicit event and memory limits.
It serializes the native recording in memory, reloads it, and checks backward and forward seeks.
Playback never starts a process or sends recorded input to a PTY.
The example writes no recording file.

Native recordings contain native snapshots. Load native recordings only from trusted sources and compatible native builds.
Use the standard asciicast import API for untrusted interchange data.
Input capture stays disabled. Output and initial snapshots can still contain secrets, including echoed input.

`replay` shows independent scrollback inspection and native screen restoration.
A screen snapshot is not a process restart or a durable recording.

## Structured intelligence

```sh
cargo run --release --locked -p terminal-engine --example intelligence
```

The example uses `ProgramReport` to encode OSC 7501 output and feeds it in split transport chunks.
It prints the resulting JSON, including source labels and the replay marker.
It also checks that a shell command-end report survives the following prompt.
A shell command-end report is not an OS process exit.
Program reports are untrusted claims. They do not authorize actions or prove completed work.
The example never infers a program's state from visible text.

## Rendering without a window

```sh
cargo run --release --locked -p terminal-engine --no-default-features --features render-cpu --example headless -- target/headless.png
EGL_PLATFORM=surfaceless cargo run --release --locked -p terminal-engine --features native-offscreen --example gpu
```

`headless` writes the PNG path shown in its output.
`gpu` requires Linux x86_64 GNU, EGL, OpenGL 4.3 or later, and installed fonts.
It presents an offscreen GPU texture and checks one explicit diagnostic readback.
It also checks that an idle presentation does not wake itself.
Neither example creates a window.
Add `LIBGL_ALWAYS_SOFTWARE=1` only when you specifically want a Mesa software check.

## Other focused examples

The root examples also cover renderer parity, images, resource lifetimes, device portability, DMA-BUF interop, and scaled workloads.
These are focused engineering checks, not prerequisites for the paths above.
See [rendering parity](rendering-parity.md) for backend checks and their platform requirements.
