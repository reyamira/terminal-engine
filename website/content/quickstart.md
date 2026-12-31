# Rust quickstart

Create a terminal session, feed it bytes, and search the resulting screen.
This example starts no process and needs no window, GPU, or renderer.

## Requirements

<Callout title="Rust and Zig are required">
Use Linux or macOS with Rust 1.96 or newer, Zig 0.17.1, `curl`, and `tar` installed. macOS is not tested or packaged.
The `session` feature builds Ghostty, so this replay example also needs Zig.
See [development](/docs/development) for build requirements.
</Callout>

<Steps>
<Step>

## Create the project

Run:

```sh
cargo new first-terminal
cd first-terminal
```

Add this dependency under `[dependencies]` in `Cargo.toml`:

```toml
terminal-engine = { version = "=2.4.0", default-features = false, features = ["session"] }
```

The `session` feature provides replay sessions and views.
Disabling default features leaves out local process ownership and other capabilities that this example does not need.

The files you will edit are:

<Files>
  <Folder name="first-terminal" defaultOpen>
    <File name="Cargo.toml" />
    <Folder name="src" defaultOpen>
      <File name="main.rs" />
    </Folder>
  </Folder>
</Files>

</Step>
<Step>

## Feed terminal bytes

Replace `src/main.rs` with:

```rust
fn main() -> terminal_engine::Result<()> {
    use terminal_engine::{Session, SessionOptions};

    let mut terminal = Session::replay(SessionOptions::default())?;
    terminal.feed(b"building\r\x1b[2Kfinished")?;
    let mut view = terminal.view()?;
    println!("Matches: {}", view.search("finished", None)?.total_matches);
    Ok(())
}
```

`Session::replay` creates terminal state without a PTY or child process.
`feed` sends bytes through the terminal parser, rather than storing them as plain text.

The bytes first write `building`.
The carriage return (`\r`) moves the cursor to the start of the line.
The escape sequence (`\x1b[2K`) clears that line, and `finished` replaces its contents.

The view searches the resulting terminal state, not the original byte stream.
Each view has its own search, selection, and scroll position while sharing the session's terminal grid.

</Step>
<Step>

## Run it

Run from `first-terminal`:

```sh
cargo run
```

Expect:

```text
Matches: 1
```

</Step>
</Steps>

## Next steps

- For a live local shell, enable `pty` and use `Session::spawn`. See [embedding](/docs/embedding).
- For bounded command execution, enable `pty` and `automation`. See [automation](/docs/automation).
- For your own process transport, use `Session::attach`. See [embedding](/docs/embedding).
- For timed playback and saved recordings, see [recording and recovery](/docs/recording-recovery).
- For screenshots or an application window, see [rendering](/docs/rendering) and [runnable examples](/docs/examples).

<Callout title="Keep package versions aligned">
Keep engine packages on the same version.
Examples that use repository scripts or source paths require a checkout.
</Callout>
