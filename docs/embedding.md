# Embed sessions and views

Use this path when your application owns the event loop, session collection, or presentation.
Enable `session` for attached streams or replay. Enable `pty` to let the engine own local processes.
See the [feature table](../README.md#features) before selecting a smaller build.

## Start with an owner

1. Choose `Session::spawn`, `Session::attach`, or `Session::replay` below.
2. Keep servicing output through final drain, including after process exit.
3. Give each independent observer its own view and update cursor.
4. Connect the event-loop waker before waiting for changes.

Run the local [live example](../examples/live.rs) from a source checkout:

```sh
cargo run --release --locked --example live
```

## Decide what the application trusts

| Input | Engine boundary | Application responsibility |
| --- | --- | --- |
| PTY output, OSC and semantic events | Parse and attribute reports. A process can print its own claims. | Do not authorize a command, payment, path or identity from displayed text or event metadata. |
| Clipboard and hyperlinks | Clipboard access defaults to denied. A link describes a target, not approval to open it. | Require user intent. Check the actual destination and scheme, not only the label. |
| Recorded output | Playback cannot grant new access to host image files or shared memory. | Keep captures private. Use portable imports for untrusted data, not native snapshots. |
| Live native restore | The caller supplies the host policy. Restoring state does not restore access rights. | Authenticate the source and check build compatibility. Do not copy permissive options from another session. |
| Remote operations | Transport identity, capabilities, permissions and writer ownership are separate checks. | Protect enrollment credentials, revoke lost devices and obtain a new writer grant after reconnect. |
| Input delivery | A receipt tracks admission or delivery, not execution. | Retain the request ID. Resolve uncertain outcomes before repeating a side effect. |

Treat a local PTY as code execution under the host account, not a sandbox.
Limit the environment, file descriptors and filesystem access before starting untrusted programs.
See [terminal intelligence](intelligence.md#clipboard-and-hyperlinks), [device authorization](device.md) and [recovery](recording-recovery.md).

## Embedding

The fluent configuration examples require RC.2 or later. Until the matching crates are published,
use `path = "../terminal-engine"` instead of the registry version below.

For example, a tool that only processes shell events needs no native toolchain:

```toml
[dependencies]
terminal-engine = { version = "=1.6.0-rc.1", default-features = false }
```

For local sessions, enable `pty`:

```toml
[dependencies]
terminal-engine = { version = "=1.6.0-rc.1", default-features = false, features = ["pty"] }
```

Registry builds resolve the matching native packages automatically. Do not add them as separate dependencies.
For a source checkout, replace `version` with `path = "../terminal-engine"`.

Cargo combines features requested by dependents. Use one Ghostty source across the workspace.
Cargo rejects two `links = "ghostty-vt"` packages, even when the versions match.
An existing host can keep its PTY and use `session` without `pty`, but must replace its native emulator.
A workspace with several engine clients should use `[workspace.dependencies]`.
Forward optional features from clients that need them.

Choose the owner of the stream:

- `Session::spawn` starts an interactive shell. `spawn_command` runs a supplied `std::process::Command` with its arguments, without adding shell hooks. Use `Scheduler::wait` and `service` to drive sessions, or integrate `set_waker`, `tick`, and `next_deadline` into the host event loop. For a final screen, wait for both exit and drained output.
- Dropping an owned session sends `SIGHUP` to the shell group and reaps the direct child. On Linux, the engine also tracks a separate foreground job if it can open and verify its leader's pidfd before hangup. The leaders share one 500 ms grace period. Linux 6.9+ supports escalation to the pinned foreground group. Older Linux kernels support only its pinned leader. On macOS, the engine relies on terminal hangup for separate foreground jobs. It does not force-stop them by a possibly reused group ID. Detached jobs and other background groups are outside this policy.
- `Session::attach` leaves the process with the host. Implement `HostTransport` for ordered writes and resize. Call `feed` for output, then `finish_attached` after the last bytes. Writes run synchronously; queue them without blocking the owner thread. See `tests/host.rs`.
- `Session::replay` and `Session::restore` do not start a process or send replies. A snapshot preserves VT state, not intelligence claims, session identity, input authority or a running program. Use trusted snapshots from a compatible native build. A reviewed file-pinned restart through `Session::resume` creates a new Linux process.

Use `Session::termination()` to distinguish normal exit, Unix signal termination
and wait failure. `exit_code` is only a numeric projection. Attached hosts can
provide structured status with `finish_attached_with_termination`.

When the host owns the session registry, use `SessionService::service_while`
with sessions in stable order, a `ServiceBudget` and an interrupt check.
Install a nonblocking waker and honor `next_deadline`. Each turn finishes healthy
sessions even when interrupted between buffers. Resize processes the finite
backlog at the old dimensions first. Attached hosts must feed earlier output
before requesting the resize.

`SessionOptions.identity` controls launch identity, ENQ and XTVERSION. Inspect
active input protocols with `input_modes()` and cursor state with `input_cursor()`.
`ReplyPolicy::Native` lets Ghostty answer queries. With `HostManaged`, the host
supplies replies via `send_reply`; `Disabled` suppresses automatic replies.
Explicit input, including paste, remains separate from query responses.

Views that follow the live screen can share one native replica. Each view keeps independent rendering state. Scrolling, search and selection stay local and can require a separate replica. Views never open new file-backed or shared-memory images. The primary session also disables these accesses and OSC clipboard access by default.

Call `View::review()` for revision-scoped review state. Use that revision for
`review_seek` and `review_set_selection`. Refresh the snapshot after eviction
or a stale revision instead of reusing old coordinates. `review_set_needle`
starts a search; `review_follow_live` returns to the live viewport.

### Choose terminal permissions

Start with the current policy to change one setting without replacing the other grants.
For example, disable title queries without disabling device-status replies:

```rust
use terminal_engine::{Session, SessionOptions};

let options = SessionOptions::bounded();
let mut policy = options.terminal_policy();
policy.title_report_enabled = false;
policy.clipboard.write_max_bytes = 1024 * 1024;
let session = Session::replay(options.with_terminal_policy(policy))?;
let applied = session.terminal_policy()?;
assert!(!applied.title_report_enabled);
assert!(!applied.clipboard.write);
# Ok::<(), terminal_engine::Error>(())
```

Title replies remain enabled by default for compatibility. A child can set a
title and later query it to inject text into input. Disable title reports
when the application does not need them. `ReplyPolicy::Disabled` suppresses
all automatic replies. Replay sessions never send replies.

The clipboard transaction budget defaults to 64 MiB. Increasing it does not grant
clipboard access. Select read and write permissions separately and install a
provider for host clipboard operations. `SemanticCapture::Full` can retain
sensitive command text. Select it only with permission to collect that data.

Use `Session::terminal_policy()` for the applied settings, not a launch-time
copy. It reads native clipboard and image settings and reports the applied
title switch. Check `graphics_capabilities()` for available transports and
`intelligence_retention()` for history capacities. None of these reports
contains captured terminal text.

### Configure a session

Start with finite retention limits for streams that need a bounded resource profile:

```rust
use terminal_engine::SessionOptions;

let options = SessionOptions::bounded()
    .with_size(120, 40)
    .with_cell_size(10, 20)
    .with_shell("/bin/sh")
    .with_cwd("/work/project")
    .with_scrollback_lines(5_000);
```

`with_size` sets columns and rows. `with_cell_size` sets pixel dimensions.
Session creation validates these dimensions.
A directory on a supplied `Command` takes precedence over `with_cwd`.
`spawn_command` uses that command, not `with_shell`.

`SessionOptions::bounded()` changes only these defaults:

| Resource | Limit |
| --- | --- |
| Scrollback bytes | 8 MiB native budget |
| Scrollback lines | Approximately 10,000 lines |
| Decoded Kitty images | 16 MiB per screen, 32 MiB across both screens |
| Event journal | Newest 1,024 events in memory; no disk journal |

Native scrollback pruning uses whole pages. Event payload sizes vary.
This profile does not cap total process memory or the owned PTY queue.
Scheduler policies can further restrict native limits.

Use `with_scrollback_bytes`, `with_scrollback_lines`, `with_image_storage_limit` and `with_event_retention` to change these limits.
Zero disables the corresponding retention or image storage.
Disabling event retention does not disable intelligence.

`SessionOptions::default()` remains unchanged: scrollback and images have no configured cap.
The default event journal retains all events in an anonymous file.
Public fields remain available for other settings and unlimited retention.
Event payloads and snapshots can contain sensitive text.

### Choose an image policy

`ImagePolicy` groups application grants and the image budget.
It sets the existing `SessionOptions` fields, without storing a second policy.
Later builder calls or field changes take precedence.

```rust
use terminal_engine::{ImagePolicy, SessionOptions};

let images = ImagePolicy::default()
    .with_storage_limit(16 * 1024 * 1024)
    .with_temp_file_access(true);
let options = SessionOptions::bounded().with_image_policy(images);
```

The default policy accepts inline image data but denies host files, temporary files and shared memory.
The example grants temporary-file access only.
When the application trusts the output source, use `with_file_access(true)` or `with_shared_memory_access(true)` for those grants.
These grants use the engine's host account.
Temporary-file transfers can delete validated files.
Shared-memory transfers can unlink named objects.
The engine checks temporary files against its temporary-directory rules.
These checks do not create a process sandbox.

The session loads and decodes each transmitted image once. Attached views share the root pixels.
Views never reopen paths or shared memory. They keep separate placements, selection, scrolling and animation edits.
Snapshot restoration can temporarily allocate a second copy. Matching roots share storage again after restoration.
Image budgets apply per screen. Session memory accounting counts shared pixels once.

Enable `session.set_image_decode_tracking(true)` to start fresh counters.
`session.image_decode_stats()` reports completed payloads, decoded bytes and elapsed decode time.
This excludes file I/O, queries, failed decodes and presentation. Disable tracking to stop clock reads.

Call `session.graphics_capabilities()?` for the effective local Kitty image capabilities.
The report reads native state, including scheduler budget changes and replay restrictions.
It reports `image_storage_limit`, `enabled`, `direct`, `file_access`, `temp_file_access`, `shared_memory_access` and `shared_memory_supported`.
Zero storage disables Kitty commands and makes all effective access fields false.
`shared_memory_supported` reports target support, independent of the budget and grant.
Windows, Android and targets without POSIX shared memory report no shared-memory access.
Target support does not prove that a sandbox or operating system will permit a particular resource.

Kitty queries use the same native permissions as image transfers.
A query attempts image decoding and reports success or failure without storing the image.
It can still read granted host resources and consume temporary files or shared-memory objects.
When storage is disabled, the engine sends no Kitty response.
Automatic responses also require a live transport and `ReplyPolicy::Native`.

Applications inside the terminal can discover graphics support with standard Kitty queries.
They do not need terminal-name checks or engine-specific environment variables.
Send this direct query, then primary device attributes (`CSI c`):

```text
ESC _ G i=4207,a=q,t=d,f=24,s=1,v=1;AAAA ESC \ ESC [ c
```

Here, `ESC` means byte `0x1b`; spaces between control-sequence parts are for readability only.
`ESC _ G i=4207;OK ESC \` confirms direct image support.
Use a distinct nonzero image ID to match each response.
An error, a device-attributes reply without the matching success, or a bounded response deadline must not imply graphics support.

Probe shared memory separately; direct support does not grant shared-memory access.
Create a POSIX shared-memory object containing three RGB bytes.
Send `a=q,t=s,f=24,s=1,v=1,S=3,i=<id>` with the base64-encoded object name as its payload.
Keep the object available until the terminal handles the query.
An `OK` response confirms access to that object under the current session policy.
The terminal unlinks an opened object, including during a query.
If the probe fails, use a supported direct transfer instead.
Queries do not change grants, retain images, or count as image decodes.
Recorded and mirrored output cannot use external queries to acquire host resources.

Some producers probe direct graphics but select shared-memory transport only through their own options.
The host can inspect `graphics_capabilities()` before offering that transport, but cannot make an unchanged producer probe it automatically.

Recording playback and portable imports remove host-resource grants, even when supplied options enable them.
Native snapshots do not preserve grants.
An application that restores trusted native state must supply its own policy.

### Execute a literal command

Enable `pty` and `automation` for one-shot commands:

```toml
[dependencies]
terminal-engine = { version = "=1.6.0-rc.1", default-features = false, features = ["pty", "automation"] }
```

```rust,no_run
use std::{process::Command, time::Duration};
use terminal_engine::automation::{ExecuteOptions, execute};

let mut command = Command::new("printf");
command.args(["%s\n", "hello from a PTY"]);
let output = execute(
    command,
    ExecuteOptions::default()
        .with_timeout(Duration::from_secs(5))
        .with_output_limit(4096),
)?;
assert!(output.success());
println!("{:?}", String::from_utf8_lossy(&output.output));
# Ok::<(), terminal_engine::automation::Error>(())
```

Arguments remain literal. Configure arguments, environment and working directory on `Command`.
`with_timeout` covers execution and final output drain. Owned PTY cleanup can exceed that deadline.
`with_output_limit` limits retained bytes, not bytes drained. Zero discards output.
Check `status` and `truncated` before using the result.
Defaults remain 30 seconds and 1 MiB of retained output.
See the [execute example](../examples/execute.rs) for result handling.

### Integrate Winit 0.30

The optional `winit` feature adds `terminal_engine::winit_adapter`.
This feature requires the source checkout until a release includes it.
It adds no dependency to builds that leave the feature disabled.

```toml
[dependencies]
terminal-engine = { path = "../terminal-engine", default-features = false, features = ["pty", "winit"] }
winit = "0.30"
```

Keep one `WinitAdapter` and `InteractionController` per input stream.
The adapter translates framework events, not application shortcuts or input authority.
The same events work with local and remote interaction controllers.

```rust,no_run
use terminal_engine::{
    Session,
    interaction::{InteractionController, InteractionTarget},
    winit_adapter::{WinitAdapter, WinitGeometry},
};
use winit::event::WindowEvent;

fn input(
    adapter: &mut WinitAdapter,
    controller: &mut InteractionController,
    session: &mut Session,
    event: &WindowEvent,
) -> terminal_engine::Result<()> {
    let geometry = WinitGeometry {
        origin: (8, 8),
        cell: (10, 20),
        grid: (120, 40),
    };
    for input in adapter.normalize(event, geometry) {
        let effect = controller.handle(
            InteractionTarget::Session(session),
            input,
            std::time::Instant::now(),
        )?;
        // Handle clipboard requests and other effects under host policy.
        let _ = effect;
    }
    Ok(())
}
```

Grant input ownership through the controller before sending terminal input.
Deliver the actual window focus state after each ownership change.
Use physical pixels for `origin` and `cell`.
Update geometry after font, size or scale-factor changes.
Initial pointer presses and wheel events outside the viewport produce no input.
Captured pointer movement retains signed cell coordinates outside the viewport.

Handle shortcuts before `normalize`.
Call `suppress_key` for a consumed press; it also suppresses repeats and release.
Set pointer `force_selection` and wheel `force_local` under host policy.
The adapter does not assign these actions to Shift.
Before changing targets, dispatch `InteractionEvent::Cancel`, then call `adapter.reset()`.
Focus loss clears framework state and lets the controller release held terminal input.

Enable Winit IME events with `window.set_ime_allowed(true)`.
Update `window.set_ime_cursor_area` from the displayed terminal cursor.
Use `preedit()` and `preedit_cursor()` for composition display.
IME commits preserve Unicode, including private-use characters.
Physical named macOS function keys lose platform placeholder text.

Wheel pixels become fractional cell deltas; line deltas retain their fractions.
The adapter reverses Winit's sign, so positive deltas move right and down.
Each device event is clamped to 256 cells per axis; excess movement is discarded.
The interaction controller owns fractional remainders and terminal routing.

Winit already maps native scancodes to [cross-platform physical keys](https://docs.rs/winit/0.30/winit/keyboard/enum.PhysicalKey.html).
Its [modifier supplement](https://docs.rs/winit/0.30/winit/platform/modifier_supplement/index.html) supplies unmodified layout text on supported desktop platforms.
The adapter leaves unavailable unshifted codepoints unset.
Winit supplies no consumed-modifier mask or lock-state flags.
The adapter estimates consumed Shift and layout-changing Ctrl+Alt text.
Hosts with an exact consumed mask can replace `KeyInput::consumed_modifiers` before dispatch.
The [kbd-winit bridge](https://docs.rs/kbd-winit/latest/kbd_winit/) targets hotkeys and adds another key enum.
It does not replace terminal text, consumed-modifier or IME handling.
The adapter therefore keeps one explicit Winit-to-engine physical-key map.

Use an event-loop proxy for wakes, not periodic output checks:

```rust,no_run
use terminal_engine::{
    SessionService,
    winit_adapter::{control_flow, event_loop_waker},
};
use winit::event_loop::{ActiveEventLoop, EventLoopProxy};

#[derive(Clone)]
enum Wake { Terminal }

fn connect(service: &mut SessionService, proxy: EventLoopProxy<Wake>) {
    service.set_waker(event_loop_waker(proxy, Wake::Terminal));
}

fn prepare_wait(
    service: &SessionService,
    interaction_deadline: Option<std::time::Instant>,
    event_loop: &ActiveEventLoop,
) {
    let deadline = service.next_deadline().into_iter()
        .chain(interaction_deadline).min();
    event_loop.set_control_flow(control_flow(deadline));
}
```

Connect the waker before checking ready work.
Service sessions on the owner thread when the user event arrives.
Deliver `InteractionEvent::Deadline` when the interaction deadline expires.
Merge engine, interaction and host deadlines before waiting.
Recompute deadlines after each service turn; no deadline means `ControlFlow::Wait`.
The helpers neither request redraws nor create timers.

## Stop an owned terminal

For event loops, call `Session::request_shutdown(grace_period)` and keep
servicing the scheduler. For a single owner that can block, use
`session.shutdown_and_drain(ShutdownOptions::default())`. The default allows
250 ms for hangup handlers within a one-second total timeout.

Check `timed_out`, `termination` and `output_drained` separately. A timeout
does not discard queued bytes or cancel shutdown. Continue servicing the
session to finish. The terminal remains available for inspection.

For a whole scheduler, call `request_shutdown_all` once. Inspect `requests()`
for individual failures, then use the normal service loop and `shutdown_status`.
One deadline covers the original set. Missing sessions do not count as drained.

This targets owned process groups, not descendants that detach into other
sessions. Linux needs process-group signaling through pidfds (6.9 or newer).
On older Linux kernels, `ShutdownSignalMode::ProcessGroupWithLeaderFallback`
allows signaling the pinned leader alone. This cannot stop its whole group.
On macOS, group signaling stops when the direct child is reaped.
Attached and replay sessions return `ErrorKind::Unsupported`.

## Resource budgets

Set `SchedulerConfig.resources` to share scrollback and decoded-image budgets across sessions. Image budgets cover both screens. Ghostty prunes whole scrollback pages, so these limits do not cap total process memory.

Use `set_session_active(id, false)` for background sessions. They still receive output. Reduced budgets can permanently discard history and images. `idle_compression_after` controls when native compression starts.

Use `service_statistics()` for counters and `diagnostics()` for detailed memory, throughput and queue information. Memory totals cover the reported allocations, not the entire process. For scheduled sessions, change individual allowances with `set_session_resource_limits`.

## Related guidance

See [diagnostics and errors](diagnostics.md), [compatibility and stability](compatibility.md), and the [capability index](../README.md).
