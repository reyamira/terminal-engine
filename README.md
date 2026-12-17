# Terminal Engine

`terminal-engine` combines Ghostty sessions, process transport, independent views and terminal intelligence in one crate. Existing users of the published `terminal-intelligence` 0.1.0 can continue using it without Ghostty.

## Embed the engine

Keep all engine crates on the same version. Use path dependencies for
unreleased features.

```toml
[dependencies]
terminal-engine = { version = "=0.2.1", features = ["automation"] }
```

Import `Session`, `View`, `Scheduler` and their core options from `terminal_engine`. Optional capabilities use `automation`, `recording`, `persistence` and `recognition`. Use `resources::Policy` for scheduler budgets.

`terminal_engine::Result<T>` now carries `terminal_engine::Error`, not a string. Match `error.kind()` for categories such as `ErrorKind::Io`, `Rejected` or `LimitExceeded`. Use `Display` for diagnostics. Automation and persistence keep their own errors for cancellation, deadlines and recovery decisions.

The default build enables `shared-io` (including `pty`), `png` and `schema`. Disable defaults to select a smaller build:

| Features with `default-features = false` | Capabilities |
| --- | --- |
| None | Pure Rust event tracking, command and prompt history. No Ghostty, Zig or PTY. |
| `schema` | JSON Schema derives for enabled models. |
| `session` | Ghostty, attached and replay sessions, scheduling, views, frame deltas and Kitty graphics. |
| `pty` | Adds local process ownership and shell integration to `session`. Uses dedicated workers without `shared-io`. |
| `png` | Adds automatic PNG decoding to `session`. |
| `accessibility` | Adds screen-reader text and semantic navigation to `session`. |
| `render-cpu` | CPU screenshots with cosmic-text and tiny-skia. No WGPU or display required. |
| `render-gpu` | Portable glyphon rendering on a WGPU 30 device and queue supplied by the caller. |
| `vulkan-interop` | Linux Vulkan DMA-BUF import and export with explicit fences. No terminal session or Zig required. |
| `automation` | Adds observation and waits to `session`. Does not require local process ownership. |
| `recording` | Adds session capture, timed playback, seeking and asciicast exchange to `session`. |
| `document` | Adds opt-in, bounded command history and historical output to `recording`. |
| `history-store` | Adds private, durable command results to `document` on Unix. |
| `recognition` | Adds content detection for text and terminal cells to `session`. |
| `persistence` | Adds compressed, versioned checkpoints and recovery to `session`. |
| `native-offscreen` | Adds native Ghostty EGL texture and DMA-BUF output to `png` on Linux x86-64 GNU. |
| `shared-io` | Selects adaptive kernel-backed sharding for owned PTYs. Enables `pty`. |

### Stop an owned terminal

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

### Source distribution and release policy

All eight workspace packages target `0.2.1`. Source bundles support offline builds.
The native packages use the distinct names `terminal-engine-vt` and
`terminal-engine-vt-sys`. The patched renderer uses `terminal-engine-glyphon`;
the optional Linux transport uses `terminal-engine-render-interop`.
Exact dependency versions prevent accidental substitution with upstream packages.
Rust import names stay unchanged. Consumers need no workspace `[patch]`.

See the [distribution guide](https://github.com/reyamira/terminal-engine/blob/main/docs/distribution.md)
for offline builds, source archives, consumer checks and registry releases.
Commands that use `scripts/` require a repository checkout or extracted source bundle.

### Capture and playback

For incremental capture, install a `stream::Sink` with `Session::start_stream`.
Its callback borrows the bytes synchronously. Do not block or re-enter the session.
Raw output can include secrets. `stream::Options` disables client input and replies
unless you enable each separately. `feed_at` accepts the host's original read time.
Use event sequence numbers for order, not timestamps. Transport acceptance does
not prove a process consumed the bytes. A sink error stops capture; do not resend
an action that may already have reached the transport.

Input events distinguish raw bytes, keyboard, mouse, focus and paste. Shell
reports follow `semantic_capture`. Set `stream::Options::delivery` to observe
completed write counts, including redacted bytes. Owned PTYs coalesce counts
between service calls. Attached hosts call `report_attached_delivery` after
actual writes. Neither event proves that the application read the bytes.

The `recording` feature adds `stream::JsonLines::new(writer)` for incremental
output without retaining the timeline. Each line includes a sequence, signed
time offset in microseconds, and event kind. Byte events use padded base64.
Call `stop_stream` to flush. This event log is not an asciicast or seekable
recording. The host owns storage, durability and recovery of incomplete lines.

For crash recovery, `start_durable_recording` writes a new private journal.
Its bounded queue stops on overflow instead of blocking terminal work.
Check the returned handle for failures. `flush` waits for durability;
`stop_stream` ends the journal. Use `start_recording_to` for a synchronous
writer of your own. Input and replies require separate consent.

Read trusted files with `recording::JournalRecovery::read`. It reports a
missing stop or an incomplete final frame separately from invalid data.
`Playback::from_shared` lets observers share one immutable recording.
Replay never sends captured input, pointer metadata or replies to a process.

Raw `Session::snapshot()` bytes contain only native VT state. To resume parsing
across a split OSC 26, 3008 or 633 terminator, also capture `checkpoint_continuation()`
at the same boundary and use `restore_with_continuation`. Recording checkpoints
and `persistence::Checkpoint::capture` do this automatically. `applied_bytes()`
counts parsed output, not queued output or acknowledged replies. Host replay
metadata is opaque and limited to 16 KiB. Do not store credentials or permissions.

Enable `recording` to capture a session from its current state.
`start_recording` keeps the timeline and seek checkpoints in memory without a limit.
Use `start_recording_with_limits` to bound retained heap capacity and event count.
The budget does not cap temporary snapshot memory or process RSS.
If the initial snapshot cannot fit, capture fails to start.
After an automatic stop, `recording_status()` returns `Some(status)` with the
reason in `status.stopped`. Call `stop_recording()` to take the replayable prefix.
The session continues.

```rust
# #[cfg(feature = "recording")] {
use terminal_engine::{recording::{Playback, Options, RetentionLimits}, Session, SessionOptions};
let mut session = Session::replay(SessionOptions::default())?;
session.start_recording_with_limits(
    Options::default(),
    RetentionLimits { max_events: 100_000, max_heap_bytes: 64 * 1024 * 1024 },
)?;
session.feed(b"first line\r\n")?;
session.resize(100, 30, 8, 16)?;
let recording = session.stop_recording().unwrap();
let end = recording.duration();
let mut playback = Playback::new(recording, SessionOptions::default())?;
playback.seek(end)?;
assert_eq!(playback.session().info().columns, 100);
# }
# Ok::<(), terminal_engine::Error>(())
```

`recording::Options::record_input` defaults to false. Obtain consent before enabling it. Output can still contain secrets, including echoed input. Playback never sends recorded input to a process. Use `play`, `next_deadline`, `tick`, `pause` and `set_speed` to drive playback from an event loop.

Use `to_asciicast` and `from_asciicast` for portable exchange. Default exports start with the visible viewport, not prior hidden history. They include subsequent output and cannot preserve unfinished escape sequences. Native snapshot extensions can include hidden history. Enable native import only for trusted recordings.

### Recovery and retention

With `persistence`, capture `persistence::Metadata` with the host's Unix timestamp in milliseconds. Pass it to `persistence::Checkpoint::capture`. Store the returned bytes before using that decoded checkpoint as the next incremental base.

Pass one session's checkpoints to `persistence::recover` in chronological order. Inspect the diagnostics before restoring the latest intact snapshot. `persistence::Retention::plan` accounts for dependencies between checkpoints when applying age, count and size limits.

Restore only trusted snapshots. SHA-256 detects corruption but cannot authenticate the writer. The host controls storage, permissions, encryption and restart. Restoration creates a replay session, never a running process.

### Finding commands and content

`search_commands` searches retained command output for a case-sensitive literal. Use `previous_command`, `next_command`, `previous_failure` and `next_failure` to navigate history. `scroll_to_command` and `scroll_to_prompt` need retained grid positions. A history record can outlive its cells.

With `recognition`, use `detect_at(column, row)` on a session or view. Treat links, paths, source locations, diagnostics, stack traces, Git references and network addresses as untrusted text. The engine never opens a detected target.

### Automation sequences

Use `automation::Sequence::new(&scheduler, id, timeout)` to chain `expect`, `send` and `expect` under one deadline. A failed step stops later sends. After input, unchanged visible text does not prove that the program responded. A fresh primary prompt requires a new prompt-start marker.

### Run one command

With `pty` and `automation`, pass a `std::process::Command` to
`automation::execute(command, Default::default())`. Each call owns a new PTY.
It does not type into an existing shell. The result includes termination
status, elapsed time, raw merged terminal output and a truncation flag.
Defaults limit capture to 1 MiB and execution to 30 seconds. Output can
contain terminal escape sequences and sensitive text.

For cancellation, call `automation::Execute::start`, share the cancellation
handle with the cancelling thread, then call `run` on the owner thread.

### Remote and container terminals

With `pty`, use `remote::Ssh` for OpenSSH or `remote::Container` for Docker
and Podman. Use `spawn` for an interactive session or pass the adapter's
`command()?` result to structured execution. Install the selected client
separately. OpenSSH ignores SSH configuration files and requires a trusted
host key and noninteractive login. Remote commands require POSIX shell quoting.
Container clients inherit their configured runtime and connection settings.
Resize delivery is asynchronous. Wait for the remote program to report its
new size before relying on the change.

The engine owns the local client process. Its exit status can indicate a
connection failure. Closing the local PTY does not guarantee that a remote
process stopped. Do not retry a command solely because a connection failed.

### Native remote sessions

`terminal-engine-remote` runs the PTY on the machine doing the work. It needs
neither SSH nor a hosted networking account. A client can leave and reattach
while the host stays alive. Stopping a standalone host ends its PTYs.
An embedded application retains its own sessions. A saved checkpoint
restores terminal state for replay, not a running process.

This checkout negotiates a common protocol version and capabilities with
new peers. It also accepts `terminal-engine/remote/2` peers with a limited
feature set. This does not extend to 0.1.3 endpoints or make arbitrary native
checkpoints portable. The local broker and applications must agree on
`terminal-engine/control/2`. New readers accept version 1 parser continuations.

For one fixed session, choose a `terminal_engine_remote::target::Target`:

- `Target::local(Arc<Host>, access)` uses the host mailbox without a network
  listener. Only trusted host code may assign access. Keep driving an embedded
  scheduler and pumping its owner while requests are pending.
- `Target::remote(network, address).await?` connects to an authenticated server.
- `Target::device(client, host_id)` uses an approved application key. It handles
  device-owned sessions and sessions published by other applications.

```rust,ignore
let mut terminal = target.attach(session_id).await?;
let initial = terminal.observation()?;
terminal.claim().await?;
let (id, status) = terminal.send("pwd\n").await?;
terminal.resize(120, 40).await?;
let current = terminal.observe().await?;
terminal.close().await?;
```

Use `target.sessions().await?` for discovery before attaching. Attachment
loads a replica, not writer authority. `observation()` reads the local copy;
`observe()` refreshes it first. Use `watch()` for the next change. For recovery
across client crashes, save your own UUID before calling `input(id, bytes)`.
`send` generates an ID and keeps the last unconfirmed ID in `diagnostics()`.
Never infer command execution from an input acknowledgement.

For the published version:

```toml
[dependencies]
terminal-engine = "=0.2.1"
terminal-engine-remote = { version = "=0.2.1", features = ["directory", "blobs"] }
```

The remote crate requires neither feature for direct PTY connections.
`directory` includes `device`. Use `device` alone to omit the directory database.
`blobs` enables the streaming export path independently.

With the optional `history-store` feature, set `"history": true` and
`"history_store": "/private/path/history.redb"` in the standalone host config.
Keep this file outside all shared directories. A device service can use
`Device::start_with_host` with `Host::with_archive` instead. Neither live
session access nor a remote history grant exposes earlier sessions.

**Pair only trusted machines.** A `serve` configuration gives each allowed
peer every hosted session, including live output and scrollback. The optional
device service below supports narrower grants. A writer can run commands as
the host user. Verify endpoint
IDs through a trusted channel before exchanging address files. A full sync
restores a native checkpoint and requires compatible native builds.

Build the host and client from the same checkout. Generate a separate key
locally on each device. The command prints only its public ID.

```sh
cargo build --release -p terminal-engine-remote -p terminal-engine-operations --features terminal-engine-operations/remote
terminal-engine-remote keygen device.key
```

Use the built binaries from Cargo's release directory. On the host, replace
`CLIENT_PUBLIC_ID` with the client's ID in `host.json`:

```json
{
  "key": "device.key",
  "peers": {"CLIENT_PUBLIC_ID": {"write": true, "history": true}},
  "commands": [["/bin/sh"]],
  "history": true
}
```

Run `terminal-engine-remote serve host.json > endpoint.json` on the host.
Copy only `endpoint.json` to the client. Verify its host ID. Keep each private
key on its own machine. The direct addresses in the file must be reachable.

```sh
terminal-engine-operations remote --key-file device.key --endpoint-file endpoint.json list
terminal-engine-operations --allow claim --allow send remote --key-file device.key --endpoint-file endpoint.json --attach UUID --claim repl
```

Replace `UUID` with the listed session ID. Use `remote ... batch` for JSON
lines or `remote ... mcp` for MCP. The client grants do not override host
policy. The Rust API also supports live revocation with `Server::set_access`.
To include the UniFFI client, run `bash crates/bindings/generate-bindings.sh --remote python`.

Direct mode disables relays and public endpoint lookup. For a self-hosted
[Iroh relay](https://docs.iroh.computer/concepts/relays), set `"relays":
["https://relay.example.org"]` on the host. Supply `--relay https://relay.example.org`
on the client. Explicit routes must use configured relays. Iroh can learn
additional routes from peers. Enforce strict relay destinations with network
egress controls. Refresh direct address files after address changes when no
configured route remains usable.

In this checkout, relay-enabled endpoints use a 2-second keepalive interval
and a 6-second idle timeout for direct paths. This costs extra idle traffic
but gives QUIC time to switch to a working relay within the 10-second request
deadline. Switching paths preserves the connection and writer grant. It does
not guarantee delivery. If a write is uncertain, check its receipt instead
of repeating it. Direct-only endpoints keep Iroh's default timers.

For optional transfers, configure `"files": {"root": "/srv/share", "max_bytes": 10485760}`
and grant `"files": true` to selected peers. Use a dedicated private directory.
`Client::upload` and `Client::download` accept single file names. They do not
replace existing files. File grants do not sandbox a shell with write access.

In Rust, use `Client::call` with `List`, `Attach`, then `Claim` for input.
Use `Replica::sync` followed by `Replica::watch` until `is_complete()`.
The host sends ordered changes or a full snapshot after a gap. A reconnect
restores the attachment, never the writer grant. Keep the UUID of each input.
After an uncertain write, query `Receipt` rather than sending again. Missing
evidence does not mean the command failed. The host tracks up to 4,096 inputs
across all sessions. A pending durable receipt keeps its slot until the host
queues the final update. If all slots are pending, new submissions return
`Busy`. Never reuse an input ID, even after eviction. The receipt records
PTY delivery, not child consumption.

`Client::negotiated_protocol().await?` reports implementation support, not
permissions. Legacy peers do not advertise optional blob streams. For network
changes use `network_change()`; on platform wake use `resume()`. To replace
the route explicitly, call `reconnect_via` with the same peer ID. Subscribe
to `subscribe_route_health()` again after the connection ends. Path migration
does not require a new claim. A replacement connection does.
Iroh 1.7 tracks multiple paths and selects one for application data.
Its default policy prefers direct paths and uses relay paths as backups.
The engine does not stripe terminal traffic or duplicate writes across links.
If an endpoint owner confirms a failed home relay, it can use
`Server::withdraw_failed_relay` to trigger a fresh selection. Keep the returned
configuration for `restore_relay`. Serialize changes to a shared endpoint.
Advertise a replacement route only after the host registers with that relay.
An owner can query `Host::writer(session).await?` and match the connection
UUID against `Server::active()`. Never treat a client's cached lease as authority.

For opt-in recovery, enable `delivery-store` and open a private
`delivery::Store` outside the owner thread. Use `Host::with_delivery` and
retain a store handle. `Store::get(peer, id)` returns evidence across host
restarts, not a way to send more input to a dead process. Records include
process and sharing generations, receipt status and recovery cursors, not
raw input or checkpoint contents. Protect the file as sensitive metadata.
Receipt and recovery metadata each default to 4,096 records and seven days.
Checkpoints update recovery metadata for the corresponding process and share
generation, not every receipt. The host keeps the input fingerprint key in
memory only. Opening an older journal removes the old key entry but does not
securely erase old database pages. A pending reservation after a crash can
mean that the PTY already received the input. Never replay it.
For trusted local callers, `Target::local_as` uses a stable application key
instead of a fresh identity for every attachment.

Use `Client::key(id, event)` for physical keyboard events. The host encodes
`KeyInput` against the live terminal modes. Keep `Input` for pre-encoded bytes.
Both use the same writer lease, UUID namespace and receipt lookup.

Run `cargo run --release -p terminal-engine-remote --example remote_perf`
for a local QUIC echo and reconnect measurement. It does not measure WAN latency.

For resumable exports in Rust, call `Client::artifact_export` on an attached
session with history permission. Save the manifest. Call `download_artifact`
with that manifest and a private read/write file opened without append mode. After
reconnection, reuse both. The client checks existing ranges and verifies
the final BLAKE3 digest. The host can evict exports and loses them on restart.
Set `"recording":true` on the machine hosting the PTY to enable recording
exports. This setting is independent of command
history. The first recording export seals capture without stopping the PTY.
Even without raw input capture, echoed secrets can appear in recorded output.

With `blobs` enabled on both ends, `Client::download_artifact_blobs` accepts
the same manifest and destination. It streams missing ranges over an authenticated
terminal connection. It reuses the bounded export cache, without a separate
filesystem store, worker runtime or public hash listener. It permits four concurrent
transfers per server and two per client. Each connection can request 256 MiB
of payload, including failed attempts. Each transfer has a 120-second network
deadline. The default `download_artifact` method remains available. Neither
method grants file access.

#### Share an existing session

Use this option inside the trusted process that owns the scheduler. Pass a
`Host` to `Server::bind` or to `Device::start_with_host`. Do not distribute the
service's private state to client applications.

```rust,ignore
let (host, mut owner) = terminal_engine_remote::Host::embedded(&scheduler);
owner.share(&mut scheduler, existing_session)?;
let device = Device::start_with_host(state_dir, config, host).await?;
```

Leave `commands` empty and disable `history` and `recording` in this device
configuration. The application controls capture on its own sessions.
Remote requests wake the existing scheduler. After `scheduler.service()`,
call `owner.pump(&mut scheduler)?` before the next wait. Keep servicing
requests while the network service shuts down. Never block that thread on
a remote operation that needs the same scheduler.

If the application already uses `SessionService`, pass its event-loop waker
to `Host::embedded_with_waker` instead. Call `share` and `pump` on the
application's `HashMap<SessionId, Session>` or implement `HostedSessions` for
its own container. Keep `SessionService` responsible for processing PTY output.

Call `owner.unshare(id)` to stop sharing without closing the local PTY.
An embedded host does not export an application's recording by default.
`owner.allow_recording_export(id, true)?` permits a remote history reader
to seal the application's recording. This includes any input the application
chose to record. Review capture settings before granting access.

With the `device` feature, `device::managed::ManagedHost::with_scheduler`
starts networking on a separate thread. Use `with_waker` for direct owners.
Keep the same owner-side share, service and pump loop. Startup, failure and
shutdown wake the owner. Read `status()` or `subscribe()` for the result.
Call `begin_shutdown()` on the owner before waiting for network cleanup.
This releases remote attachments, not the application's local terminals.

### Shared device service (optional, Unix)

Build `cargo build --release -p terminal-engine-remote --features device`.
Use `terminal-engine-device` from the release directory. Each machine runs one
service. A service can host PTYs, connect to other hosts, or do both. The two
roles are independent: adding a host never authorizes it to connect back.

`device` includes private routes, enrollment, the local broker and connections
through configured relays. Enable `discovery` for mDNS, DNS or pkarr,
`relay-server` to host a TLS relay, or `tailnet` for LocalAPI policy checks.
Each feature enables `device`. To build all three services together, use
`--features discovery,relay-server,tailnet`. Configuration for an unavailable
service is rejected, not silently ignored.

On the host, save `{"commands":[["/bin/sh"]],"history":true}` in `host.json`.
Keep configuration, app credentials and backups outside the private state directory.
Run these commands with a new directory name. The parent directory must exist.

```sh
terminal-engine-device init host-state
terminal-engine-device serve host-state host.json
```

On a client machine:

```sh
terminal-engine-device init client-state
terminal-engine-device serve client-state
```

In another terminal on each machine, open `terminal-engine-device panel DIR`
with the corresponding state directory. Use `invite` on the host. Enter `redeem`
on the client and paste the ticket privately. For interactive approval, compare
the client's public ID with `pending` on the host before `approve ID`.
An automatic ticket authorizes its first redeemer without another prompt.
Treat it as a password. Do not place it in shell arguments or logs.

Use `sessions` and `share SESSION_UUID` for temporary access to one session.
The invitation expires within five minutes. The access deadline starts at
creation, not redemption. By default the host shares visible text without
concealed cells, scrollback or exports. History sharing can expose previous
output and recordings. Guest grants never enable file transfers.
Secrets displayed on screen remain visible. Write access grants the shell's
OS permissions. For untrusted writers, isolate the shell from service credentials.

To join without enrollment, run `terminal-engine-device guest` and supply
the ticket on standard input. Use a separate invitation for each observer.
If the invitation permits control requests, enter `request-control`. The
owner reviews `guests` and uses `approve-control ID` for handoff. The guest
must enter `reconnect`, then `claim`. To withdraw control, use `release-control ID`.
Use `revoke guest ID` to end access or `revoke invitation TICKET` before redemption.

`active` lists inbound connections. `disconnect UUID` ends one connection;
`revoke device ID` also prevents automatic enrollment with older invitations.
Other devices can still redeem those invitations. After a grant expires, use
a fresh invitation. `forget ID` only removes an outbound contact.
`diagnostics` shows local counters.

#### Authorize applications

Run `terminal-engine-device app-key app.key` as the application user.
Enter `grant app PUBLIC_ID` in the client panel. Give the app only the
service's public loopback address (the JSON line printed by `serve`) and
its own key. Save the address as `endpoint.json` and refresh it after restart.

```sh
echo '{"op":"hosts"}' | terminal-engine-device app endpoint.json app.key
echo '{"op":"status"}' | terminal-engine-device control client-state
```

Both commands read one JSON object per line. The owner can use all
`device::Control` operations. Apps can use `hosts` and `remote`, for example
`{"op":"remote","host":"HOST_ID","session":null,"request":"list"}`.
Supply the session UUID for session operations. Use `claim` before input
and `release` when finished. In Rust, use `device::DeviceClient` for apps
and `device::control` for the owner. Address discovery is not authorization.

Owner administration has separate capacity from long-running terminal watches.
Keep the cursor returned by `sync` or `watch` intact. A change between a
visible-only screen and full history requires a new snapshot. The host selects
it automatically. An application must discard the previous screen on replacement.

An app identity proves possession of its key, not the name of the executable.
Use a separate OS account or sandbox for the service if apps are untrusted.
Never give apps access to `owner.key`, `device.key` or the registry. File
permissions alone cannot isolate processes running as the same user.

#### Publish sessions from separate local processes

Run one device service. Give each publisher its own key and a separate
owner-approved `Control::SetPublisher` grant (`grant publisher ID` in the panel).
Client approval alone does not permit publication. Never copy the device key
to an application. A device accepts up to 16 publishers.

Give `DeviceClient::publish` an `Arc<Host>` and an explicit selection from
`publishable_sessions`. Keep the returned `Publication` alive. Each publisher
uses one authenticated local connection for up to 256 sessions. The device
routes terminal streams back over it, without opening an application listener.
If the connection ends or shared membership changes, publish again explicitly.
Keep pumping embedded owners until `Publication::shutdown` finishes.

#### Keep live shells independent of an application

Build `terminal-engine-supervisor` with `device`. Use a separate private
state directory and a trusted device public ID. For example, put
`{"commands":[["/bin/sh"]],"lifetime":{"policy":"until_stopped"}}` in `config.json`.

```sh
terminal-engine-supervisor init DIR DEVICE_ID
terminal-engine-supervisor serve DIR config.json
```

Run `serve` under a process manager separate from the UI and device service.
Use `terminal-engine-supervisor inspect DIR` to discover live session IDs.
For direct local attachment, configure `local_apps` with application public
IDs and terminal-only grants. Connect with `Target::remote` to the reported
loopback endpoint using the approved application key. Never give an app
the supervisor's controller key.

To publish, approve the supervisor's publisher ID on the device. Run
`terminal-engine-supervisor republish DIR DEVICE_CONTROL.json SESSION_ID...`
with the selected IDs. Repeat with the current control file after a device
service restart. `withdraw DIR` stops publication, not the PTYs. Use `stop DIR`
for orderly shutdown. In Rust, call `Supervisor::prepare` before launching
commands. This reserves the private directory before any command can run.
The supervisor requires a standalone host, not an embedded scheduler.

An abrupt supervisor exit can leave children running. For crash cleanup on
Linux, run `serve` as an unprivileged systemd service with `KillMode=control-group`
and `SendSIGKILL=yes`. Keep descendants in that service's cgroup. A PTY can
start a separate session, so process-group cleanup alone is insufficient.

#### Typed application clients

With `terminal-engine-remote`'s `device` feature, use `DeviceClient::new`
with the public local endpoint and the application's own key. `hosts()` lists
saved hosts. `sessions(host)` queries the selected host. Neither operation
creates a writer lease.

```rust,ignore
let mut replica = terminal_engine_remote::Replica::new();
client.sync(host, session, &mut replica).await?;
client.claim(host, session).await?;
let id = terminal_engine_remote::Uuid::new_v4();
let status = client.input(host, session, id, b"pwd\n".to_vec()).await?;
client.release(host, session).await?;
client.watch(host, session, &mut replica).await?;
```

Keep the input ID until the result is known. After an uncertain outcome,
call `receipt(host, session, id)` instead of repeating the input.
For keyboard events, use `client.key(host, session, id, event)` instead of `input`.
Use one replica per host and session. `watch` waits for changes without polling.
For a device handle without an initial network request, use `target::TargetClient::new` with
an `Arc<DeviceClient>`, host ID and session ID. It owns its replica.
Claim explicitly before writing. After a cancelled or failed write, query
the receipt and reclaim or release. `close` releases the writer without
closing other targets. Never automatically retry uncertain input.

For Python, Swift and Kotlin, use
`crates/bindings/generate-bindings.sh --device python swift kotlin`.

#### Private session directory

Build both services with `--features directory` instead of `--features device`.
Add `"directory": true` to both configuration objects. Omission disables it.
To generate bindings with directory lookup, use `--directory` instead of `--device`.

Use `client.directory(host).await?` or `{"op":"directory","host":"HOST_ID"}`.
The approved app gets the host ID, session IDs and an exclusive Unix expiry.
Each refresh checks the current host grant and the local app grant.
Pending approval and a saved address alone do not authorize a read.

Pass the last entry to `client.watch_directory(&entry).await?` to wait for
membership changes. The host subscribes before comparing the visible session
IDs. A change between calls therefore does not require polling. A notification
triggers a fresh authorized read, not permission to use the previous entry.
The cursor excludes renewal timestamps. Discard expired metadata even while
a watch is pending. Cancel the wait by dropping the future. Generated clients
accept a timeout in milliseconds.

The service transfers signed Iroh Docs records over authenticated device RPC.
It does not expose a general Docs, Gossip or Blobs listener. Each device shares
one private `directory.redb` cache across applications. The directory excludes
terminal contents, credentials, paths and titles.

Only the owner can request `{"op":"cached_directory","host":"HOST_ID"}`.
This last-known view can outlive a remote change until the next refresh or
expiry (at most two minutes). A denied refresh clears the cached record.
The service never uses cached entries for access decisions or as a fallback.
Backups exclude the cache. Key rotation discards it.

#### Offline backup and recovery

Stop the service before `backup DIR NEW_BACKUP`, `rotate DIR NEW_BACKUP` or
`recover DIR BACKUP`. These are `terminal-engine-device` subcommands.
Protect backups as private keys. Rotation changes the public identity;
revoke the old ID and approve the new one on other hosts. Recovery restores
device identity and contacts, not old approvals or invitations. Reapprove
apps and clients. Restarting the host does not restore running processes.

#### Optional private infrastructure

The `serve` JSON accepts `relays` and `files` as above. Discovery defaults
to a private in-memory directory. With `discovery`, set `discovery.mdns` to `true` only on
trusted LANs. Set `discovery.dns` to your DNS origin and `discovery.publisher`
to your own pkarr URL for signed relay publication. No public lookup is required.
Use `discover` to inspect addresses; `remember` saves a verified host.

With `relay-server`, `terminal-engine-device relay relay.json` runs a separate TLS relay. Set
`enabled` to true, `http_bind` and `https_bind` to socket addresses, and
`certificate` and `private_key` to PEM paths. Set `approved` to an array of
allowed endpoint IDs. Restart after editing the list. Relay permission does
not grant terminal access.

For Tailscale or Headscale, build the host with `tailnet`. Opt in with `tailnet.enabled` and the absolute
`tailnet.socket` path to the trusted Tailscale LocalAPI. Use `tailnet` in
the panel to query peers. `join_tailnet` accepts a `contact` with `name`
and `addr`. The host checks the direct tailnet path, device identity and
an application capability containing `{"endpoint":"DEVICE_ID","grant":{"access":{},"expires":UNIX_SECONDS}}`.
The default capability is `https://terminal-engine.dev/cap/device`. Configure
`max_access`, `max_session` and `max_ttl_secs` under `tailnet` on the host.
An imported grant lasts at most five minutes. External policy changes do
not cancel an issued grant immediately. Revoke it locally for immediate removal.
After an imported grant expires, repeat `join_tailnet` for a fresh policy
check. An external policy cannot renew an expired local grant.

For isolated Linux outage and NAT migration checks, run
`cargo run --release --manifest-path scripts/patchbay/Cargo.toml -- --require`.
For a direct → relay → direct check, append `relay` to that command.
The lab runs its own relay and drops UDP in a private network namespace.
It checks input during the outage with and without a network-change notification.
These checks need unprivileged user namespaces, `ip`, `nft`, `tc`, netem and devpts.
Exit 77 means the platform cannot run the lab.
Append `shaped` to test migration with delay, loss and a rate cap. Use
`multi-relay` to exercise the loss of successive self-hosted relays. Neither
test crosses a real WAN. For two authorized machines, follow the [wan_pair
example](crates/remote/examples/wan_pair.rs). Use separate test identities.

For a live read-only check, run `cargo run -p terminal-engine-remote --features tailnet --example reliability_tailnet -- --help`.
`status` checks one LocalAPI socket without contacting peers. `listen` and
`dial` require two nodes with preconfigured test keys and capability grants.
Neither mode enrolls devices or changes policy.

To exercise writer turnover with two long-lived devices and a live PTY, run
`cargo test -p terminal-engine-remote --features device --test device device_soak -- --ignored`.
Set `TERMINAL_ENGINE_SOAK_ROUNDS` for the desired number of revocation cycles.

### Private Iroh experiments

These standalone experiments use local test identities and loopback sockets.
They do not change the engine's dependencies, enrollment or discovery defaults.

```sh
cargo run --release --locked --manifest-path scripts/iroh-lab/Cargo.toml --features blobs --bin blobs
cargo run --release --locked --manifest-path scripts/iroh-lab/Cargo.toml --features directory --bin directory
```

The benchmark compares one export through the default transfer, a separate
Iroh filesystem store and the integrated `blobs` feature. Loopback timings
do not predict performance over a WAN. The experimental directory uses Docs for
replicated metadata and Gossip for hints. The host remains responsible for
permissions. Revocation cannot erase metadata a peer has already copied.

On Linux, compare larger transfers with network delay and packet loss:

```sh
cargo build --release --locked --manifest-path scripts/iroh-lab/Cargo.toml --features blobs --bin blobs
scripts/iroh-lab/transfer-bench.sh "${CARGO_TARGET_DIR:-scripts/iroh-lab/target}/release/blobs"
```

This requires unprivileged user and network namespaces, `ip`, `tc`, `ethtool`
and `ping`. The experiment changes only the isolated loopback interface.

### Resource budgets

Set `SchedulerConfig.resources` to share scrollback and decoded-image budgets across sessions. Image budgets cover both screens. Ghostty prunes whole scrollback pages, so these limits do not cap total process memory.

Use `set_session_active(id, false)` for background sessions. They still receive output. Reduced budgets can permanently discard history and images. `idle_compression_after` controls when native compression starts.

Use `service_statistics()` for counters and `diagnostics()` for detailed memory, throughput and queue information. Memory totals cover the reported allocations, not the entire process. For scheduled sessions, change individual allowances with `set_session_resource_limits`.

### Embedding

For example, a tool that only processes shell events needs no native toolchain:

```toml
[dependencies]
terminal-engine = { path = "../terminal-engine", default-features = false }
```

Cargo combines features requested by dependents. Use one Ghostty source across the workspace. Cargo rejects two `links = "ghostty-vt"` packages, even when the versions match. An existing host can keep its PTY and use `session` without `pty`, but must replace its native emulator. A workspace with several engine clients should use `[workspace.dependencies]` and forward optional features from the clients that need them. For publication to crates.io, the engine and both native dependencies need registry releases first.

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

Set explicit scrollback, image and event limits for untrusted streams. By default, scrollback and images have no configured cap and the event journal uses an anonymous file. `event_retention: Some(0)` disables journal retention without disabling intelligence. Event payloads and snapshots can contain sensitive text.

### Accessibility and headless screenshots

With `accessibility`, use `accessibility::AccessibilitySnapshot::from_session`
or `from_view` to inspect the visible viewport. Navigate logical lines and
native prompt, command and output regions. Shell regions depend on OSC 133
markers, not guesses about prompt text. Refresh positions after a revision
change. Keep one `AccessKitTree` per observer. Forward its updates to the
host's platform adapter and translate selection requests with `selection_action`.
The host owns window focus and platform accessibility registration.

With `render-cpu`, reuse `headless::Renderer` across captures.
`render_session`, `render_view` and `render_frame` return an owned screenshot
with RGBA pixels and PNG export.
For repeated frames, keep one `renderer.target()` per view. A target retains
its pixels and shares font and glyph resources with the other targets.
Supply font files through `RenderOptions` for machines without system fonts.
Match the renderer and terminal cell sizes for image alignment. The example
writes `target/headless.png`. Screenshots and accessibility trees can reveal
sensitive terminal output.

### Choosing a presentation path

With `render-cpu`, use `rendering::Renderer::new(policy, options)` for CPU
screenshots or native EGL. Add `native-offscreen` on Linux x86-64 GNU for EGL.
Without a supplied device, `Auto` tries native EGL before CPU.

Enable both `render-cpu` and `render-gpu` to use an application's WGPU device
with automatic CPU fallback. Supply one resource pool per device:

```rust,no_run
# #[cfg(all(feature = "render-cpu", feature = "render-gpu"))]
# fn capture(resources: &terminal_engine::wgpu_renderer::GpuResources,
#            view: &mut terminal_engine::View) -> terminal_engine::Result<()> {
use terminal_engine::rendering::{Renderer, RenderPolicy};
let mut renderer = Renderer::new_with_gpu(RenderPolicy::Auto, Default::default(), resources)?;
let pixels = renderer.render_rgba(view)?;
# Ok(())
# }
```

`Cpu` never uses the device. `Gpu` returns errors instead of switching to CPU.
With `Auto`, inspect `fallback_reason()` after a failed GPU initialization or
device loss. Call `rebind_gpu` with fresh resources to resume GPU rendering.
Query `gpu_backend()` to distinguish portable WGPU from native EGL.

`GpuResources::new` leaves the application's device-loss callback intact.
If the application already handles device loss, capture `resources.device_loss_notifier()`
and call `notifier.notify(reason, message)` in that callback. Otherwise, call
`resources.install_device_lost_callback()` once per device. Keep driving WGPU
events so the callback runs.

Keep one renderer per active view. Query `cell_size()` before creating a session.
CPU and WGPU share geometry; native EGL can use different font metrics.
`render_rgba` and `render_png` accept a mutable session or view.
`render_texture` leases a native EGL texture. `render_portable_texture` gives
access to the WGPU texture and `encode_present` without reading pixels back.
If the device fails, a texture request returns an error. Use a pixel request
for CPU fallback or bind a new device.

With `render-gpu`, the application owns adapter selection, presentation and
device recovery. This path does not require `native-offscreen` or `render-cpu`.
Use the `wgpu_renderer::wgpu` re-export for version-compatible types. Create
one `GpuResources` per device and one renderer per independently updated view.
The engine does not request a second device or read pixels back for display.

For a new terminal device, pass `&GpuResources::recommended_device_descriptor()`
to `adapter.request_device`. This selects WGPU's `MemoryHints::MemoryUsage`
instead of reserving larger blocks for throughput. If the application already
has a device, reuse it. Constructing `GpuResources` cannot change its allocator.
Share the pool across views with matching font and cell settings to reuse the
glyph atlas. Each view still needs its own output texture.

To match a native renderer, use its `metrics()` for cell dimensions and
`baseline()` for the distance from the cell top in physical pixels.
Read these again after changing fonts or DPI.

```rust,no_run
# #[cfg(feature = "render-gpu")]
# fn draw(device: &terminal_engine::wgpu_renderer::wgpu::Device,
#         queue: &terminal_engine::wgpu_renderer::wgpu::Queue,
#         view: &mut terminal_engine::View) -> terminal_engine::Result<()> {
use terminal_engine::wgpu_renderer::{GpuResources, RenderOptions};
let resources = GpuResources::new(device, queue);
let mut renderer = resources.renderer(RenderOptions::default())?;
renderer.render(view)?;
let texture = renderer.native_texture();
# Ok(())
# }
```

For an application-owned target, use `set_target` with a matching texture.
Use `encode_present` to copy the rendered content to a presentation texture.
Use `Readback` only when the host needs pixels in CPU memory.

### Multiple views and retained presentation

Prefer `Scheduler` when the engine can own the terminals. Keep one
`PresentationSchedule` per renderer and session. After `service`, check
`presentation_ready` and use `present` or `present_gpu`. Unchanged frames do
not schedule another turn. Use `wait_for_presentation` or arm the external
event loop with `presentation_deadline`. Invalidate after surface changes.
Use `SessionService` when another component must own the collection.

Use `GpuBatch::new(&resources)` for views on one resource pool. Call `encode`
for native output or `render` for a full presentation. Call `submit` once.
Dropping a batch discards its commands and forces fresh draws next time.
Do not interleave other updates on the same pool while a batch is open.

For a compositor texture that preserves its contents, keep one `PresentationTarget`
per texture and call `GpuBatch::render_damage`. The engine combines adjacent
changed rows. It copies RGBA8 regions or draws with a scissor for conversion.
Invalidate the target after another writer changes it. Use full presentation
for swapchain images with unknown contents. Outside a batch, commit the receipt
from `encode_present_damage` only after submitting its encoder.

`ManagedRenderer` takes a resource pool and a retained-byte budget. Register
each view with `insert`, then use `set_visibility` when a tab or window changes.
Keep feeding every session. Pass `(ManagedViewId, Source)` pairs to `render`.
Only focused and unfocused visible views draw. Background, hidden, minimized
and suspended views catch up on their next visible update.

The manager evicts the least recently used inactive views first. It keeps
visible output even when that exceeds the budget. Check `ManagedFrame::pressure`
for the excess. The estimate includes shared atlases, owned textures, buffers
and selected CPU caches, not driver residency or application-owned targets.
Use a separate pool to isolate a manager's budget.
Managers sharing a pool count each other's managed allocations. Each manager
can evict only its own views. Call `reclaim()` on each manager when pressure
changes, or `evict_inactive()` to drop all of its inactive view allocations.

Forward host memory notifications with `set_memory_pressure` on the scheduler
and manager. Elevated pressure halves the budget. Critical pressure quarters
it and evicts inactive views. Restore normal pressure when the host recovers.
After device loss, create a replacement `GpuResources` pool and await
`recover(&resources)`. Rebind external targets and supply visible sources again.

Both portable renderers use `RenderOptions.typography`. For example,
`options.typography.features = vec![(*b"ss01", 1)]` selects a stylistic set.
Use `ShapingBoundary::Cell` to prevent ligatures across cell boundaries.
Face overrides, fallback order, weights, thickening and emoji preferences
depend on the available fonts. Set `cell_width`, `cell_height` and `baseline`
on the render options and `offset_x` on the typography settings.

See the [rendering parity audit](https://github.com/reyamira/terminal-engine/blob/main/docs/rendering-parity.md) before replacing
the native renderer.

### Rendering checks

Run `cargo run --release --locked --no-default-features --features render-cpu,render-gpu --example gpu_portability -- --backend vulkan`
on a Vulkan host. Use `metal` on macOS or `dx12` on Windows. The probe requires
a hardware adapter. The portable GPU workflow builds both targets on hosted
runners. Only a manual dispatch with `hardware=true` runs the native GPU probes
on trusted self-hosted runners.

For local compilation without linking or GPU access, run
`scripts/check-gpu-portability.sh prepare --target aarch64-apple-darwin` once,
then `scripts/check-gpu-portability.sh check --target aarch64-apple-darwin`.
Use `x86_64-pc-windows-gnu` for Windows. Preparation uses a private Rust toolchain
under the Cargo target directory. For offline checks, cache the source archive
and set `GHOSTTY_ZIG_SYSTEM_DIR` to the populated Zig package directory.

Run `cargo run --release --no-default-features --features render-cpu,render-gpu --example render_scale -- gpu scale`
for eight active sessions, scrolling, alternate-screen updates and a 3840 × 2156
repaint. Replace `gpu` with `cpu` for software rendering. Replace `scale` with
`fidelity` for block and Kitty image checks, or a PNG path for the small benchmark.
Install FantasqueSansM Nerd Font Mono for comparable ligatures. The harness checks
retained output against a fresh render. Batch time includes all active panes.
Draw time ends at submission. Total time includes RGBA readback. Linux DRM
memory counters, when available, are separate from process RSS.

For a matched comparison on Linux, run
`cargo run --release --locked --no-default-features --features render-cpu,render-gpu,native-offscreen,vulkan-interop --example gpu_compare -- --frames 41 --warmup 5 --drm-node /dev/dri/renderD128 --output target/gpu-compare`.
The harness uses separate processes on one GPU. It measures from terminal input
through CPU-owned RGBA readback, not presentation. It saves PNG pairs, raw samples,
process CPU time and per-client DRM memory snapshots. VRAM samples are not peaks.
Use `WGPU_VALIDATION=1` for a separate validation run, not for timing.

For GPU-only measurements, add `--direct --views 1,4,16,32,64` to the
`gpu_compare` arguments. The harness updates independent sessions and views.
It waits for all EGL pbuffer blits or WGPU batches with retained damage copies.
The default matches `ManagedRenderer`: two visible views per submission.
Use `--batch-size N` to compare other sizes on your device.
It reads back the final targets outside the timed region. These measurements
exclude window scheduling, display refresh and scanout.

For image-heavy workloads, run
`cargo run --release --locked --no-default-features --features render-cpu,render-gpu,native-offscreen,vulkan-interop --example gpu_images -- --output target/gpu-images`.
This compares overlapping placements, sparse updates, movement and replacement
with two generated RGBA images. The report separates terminal input from rendering
and GPU completion. Pixel checks and readback run outside the timed region.
`encode_through_submission` excludes the explicit completion wait. On supported
WGPU devices, `gpu_commands` measures the encoded rendering and presentation
interval with GPU timestamps. It excludes preceding queue uploads.

For visual comparisons, run
`cargo run --release --locked --no-default-features --features render-cpu,render-gpu,native-offscreen,vulkan-interop --example gpu_parity -- --output target/gpu-parity`.
Compare the native EGL, WGPU and CPU PNGs and inspect `metrics.json` by region.
The checks distinguish missing or stale content from differences in color and
rasterization. A successful run does not mean the images are identical.

To compare 64 visible terminals with one visible terminal on Linux, run
`cargo run --release --locked --no-default-features --features render-gpu,vulkan-interop --example gpu_managed`.
All 64 sessions receive output in both cases. The example checks restored
pixels outside the timed region. Set `-- --budget-bytes N` to vary retention.

To check repeated resizing, view destruction, device replacement and pool pressure, run
`cargo run --release --locked --no-default-features --features render-cpu,render-gpu,native-offscreen,vulkan-interop --example gpu_stability`.
Add `-- --extended` for 100 batches. The JSONL report records file descriptors,
resident memory and DRM allocations after each batch. Use `-- --help` to adjust
the duration, workload or resource limits.

For the native EGL and DMA-BUF interoperability probe, run
`EGL_PLATFORM=surfaceless cargo run --no-default-features --features render-cpu,native-offscreen --example render_interop`
on a supported Linux GPU. A native texture lease is not a portable DMA-BUF.

### Linux Vulkan transport

For a WGPU terminal producer, enable `render-gpu` and `vulkan-interop`.
For a standalone compositor, use `default-features = false` and enable only
`vulkan-interop`. Both can use `terminal_engine::dmabuf::wgpu` for compatible types.

The producer copies BGRA pixels into a bounded pool of linear DMA-BUF images.
It does not export arbitrary WGPU textures. The consumer waits on the producer's
`sync_file` fence on the GPU. The pool waits for the return fence before reuse.
If all slots are busy, `try_publish` returns `None` instead of blocking.

Use the same physical GPU and a trusted peer. The
[interop guide](https://github.com/reyamira/terminal-engine/blob/main/crates/native/render-interop/README.md) covers ownership, queue
serialization and the `vulkan_process`, `vulkan_export` and `vulkan_ghostty` examples.

### Portable display behavior

Use `headless::Target` or `wgpu_renderer::GpuRenderer` for retained updates.
Both draw the session's preedit text without sending it to the PTY. After a
render, use `ime_rect()` for the candidate window. Coordinates include padding
and use physical pixels from the top left. The host owns OS text input.
Live sessions and independent views use their own search matches. Selection
takes precedence. Plain `Frame` excludes search state and image storage.
For detached rendering, call `RenderableFrame::capture` with `FrameCaptureOptions`.
Use `render_captured(&capture)` on CPU or `render(&capture)` on WGPU.

For styled text, call `set_composition(Some(composition))`. Convert platform
caret, selection and style ranges to UTF-8 byte offsets at grapheme boundaries.
Use `cancel_composition()` to hide preedit. Use `set_composition(None)` to
resume session preedit. Native EGL still uses plain composition.

Report focus with `set_focused` and visibility with `set_cursor_visible`.
On terminal activity or `next_deadline()`, render again. DEC mode 2026 holds
the previous image until release or a one-second timeout. A first held frame
has a blank background. Rendering does not stop VT input or frame capture.
For managed views, supply active hold sources even when hidden at expiry.

Set `RenderOptions::appearance` for opacity, contrast, faint text and
cell-relative highlight colors. Screenshots and `RgbaImage` use straight alpha.
Native WGPU textures and raw `Readback` use premultiplied sRGB code values.
Kitty placement compositing runs on the GPU for WGPU, including scaled crops.
`RenderOptions::background_image` takes host-provided RGBA pixels for either
backend. The background covers the viewport, not the surrounding padding.

Only use trusted application code with `GpuRenderer::set_postprocess_shaders`.
Never pass WGSL from terminal output. Each `PostprocessShader` defines
`fn postprocess(color: vec4<f32>, uv: vec2<f32>) -> vec4<f32>`. Supply time
with `set_postprocess_time` and schedule frames in the host. Active effects
redraw the entire target. Pass an empty shader slice to disable them.

### Shader compatibility

The engine uses `terminal-engine-glyphon` 0.2.1, based on glyphon 0.12 sources in `crates/vendor/glyphon`.
The vertex shader constructs its output directly to avoid invalid SPIR-V layout
decorations on Vulkan 1.3. See [wgpu #7696](https://github.com/gfx-rs/wgpu/issues/7696).

### Commands, observations and updates

Terminal Engine provides Bash, Zsh and Fish execution context hooks under
MIT OR Apache-2.0. Fish also uses Ghostty's MIT integration. Bash uses `--rcfile` and reads
login profiles, but Bash does not set `login_shell` or run its logout file.
Use Bash 4.4 or later with `promptvars` enabled for completion events.
If the Bash profile already installs systemd's OSC 3008 prompt and command
hooks, the engine uses them instead of reporting duplicate contexts.
To check all three shells, run `cargo test --features pty --test shell_integration -- --ignored`.
Set `shell_integration` to `false` for unmodified login-shell startup.
The native-input bundle includes upstream Ghostty source, not just the files
compiled into the engine. Review that archive separately before redistribution.

The hooks use OSC 3008 to delimit shell and command contexts. Bash and Zsh
also report continuation prompts. Fish closes a command scope at the next
prompt. Remote identity and nested activity require explicit reports.
The engine does not guess from prompt text.
For a live PTY, `termination()` reports process exit even when output remains.
Keep servicing the session through the final drain. Terminal intelligence then
closes any remaining command and context after parsing the last shell reports.

Shell integration emits OSC 133 markers. `Session::command_history()` borrows up to 256 commands and 256 primary prompts. Command IDs are session-local. `last_failure()` uses only explicit nonzero exit codes. `duration()` requires both start and end markers. Replay timing measures delivery, not the original process. Use `Intelligence::apply_at` for externally timed events.

`command_output(id)` reads the current primary grid between explicit output-start and command-end markers. It does not copy output into history. Rewrites can change the text. Missing markers, pruned cells and the alternate screen can make output unavailable. Use `ScrollNavigation::Prompt { delta }` for viewport navigation. By default shell journal entries report `command_reported` and `error_reported` instead of command lines or error text. Set `semantic_capture` to `SemanticCapture::Full` only with consent to retain sensitive command and error data.

Sessions also normalize VS Code OSC 633 shell reports. Treat terminal reports
as claims, not proof of process identity, authorization or successful delivery.
`activity_intelligence()` reports current state. `signal_transitions(after)`
reports retained changes, including intermediate states within one parser turn.
Save the signal cursor separately from frame revisions and `events()` cursors.
If retention leaves a gap, obtain a fresh baseline. Never infer a missing event.

Use `automation::Sequence::send_paced` to space literal bytes, or `delay` between
`keyboard` and `mouse` actions. `with_budget` bounds work per poll. When a poll
returns an already due deadline, service other ready work before resuming.
Pacing never extends the sequence timeout.

```rust
# #[cfg(feature = "session")] {
use terminal_engine::{FrameDeltaCursor, Session, SessionOptions};
let mut session = Session::replay(SessionOptions::default())?;
let mut consumer = FrameDeltaCursor::new();
assert!(session.frame_delta(&mut consumer)?.is_reset());
session.feed(b"\x1b]133;C\x07done\x1b]133;D;0\x07")?;
assert_eq!(session.last_command_output()?.as_deref(), Some("done"));
let update = session.frame_delta(&mut consumer)?;
assert!(!update.is_reset());
# }
# Ok::<(), terminal_engine::Error>(())
```

Keep one `FrameDeltaCursor` per consumer. `Session` and `View` return borrowed row replacements or moves, metadata, and changed placements. Apply moves against the previous frame, not against partially updated rows. Only apply a delta when `base` matches the last applied token or is `None` (full replacement). After a lost update, pass the last applied token to `resume_from` before capturing again. Conservative native invalidations can resend whole rows.

With `automation`, use `automation::Wait::new` for current state or `after_input` to require fresh observations. Conditions cover visible text, quiet output, drained exit, revision changes and prompts. `poll` fits a host event loop. Recheck after notifications or the returned deadline. `run` drives the scheduler and forwards all updates to your callback. `cancellation_handle` lets another thread interrupt a blocked wait. Fresh output does not prove that a command succeeded.

Use `Condition::ProgramStatus` for current state and `Condition::SignalAfter`
for a report after a known signal revision. A reported completion can precede
another status in the same read. Combine conditions with `All` or `Any`.
`Idle` measures output inactivity, not application readiness. `Exited` requires
both process exit and final drainage. No condition silently falls back to text.

When received PTY output still needs parsing, `Wait::after_input`,
`Capture::after_input` and guarded sends return `PendingOutput` before submitting
input. Service the scheduler and check a new observation before acting.
Sequences defer input under their original deadline. These checks distinguish
queued output from new observations, not which command caused the output.

`automation::Subscription` evaluates waits from scheduler updates and deadlines.
Use `automation::Capture` to coordinate an observation with synchronized output.
Treat a safety timeout separately from a program releasing its display hold.

`Scheduler::set_service_time_budget` sets a soft limit. Even a zero slice lets
the first session parse one buffer. Caller deadlines, cancellation and explicit
byte limits still apply. To do finish work only, set `ServiceBudget::bytes` to
`Some(0)`. The automation owner accepts 256 queued
requests by default. Configure `Owner::spawn_with_config` for a different limit.
Check `Owner::statistics` for pressure. A full mailbox is not a stopped owner.

For owned PTYs, set `TransportLimits` with `Session::set_transport_limits`.
Input, spool and output byte ceilings are optional. Zero stops new admission.
Share a `TransportBudget` across sessions with `set_transport_budget` for
aggregate limits. Inspect `transport_diagnostics` before changing the limits.
Spool limits count retained file lengths, including consumed prefixes. A
session releases this capacity when it drains a segment (at most 1 MiB),
rolls back an append or closes the spool. Filesystem block overhead is separate.

Use `Session::capture_output_barrier` and `output_barrier_reached` for already
received output, not future application responses. For an owned PTY,
`send_with_receipt` and `input_delivery` track writes, not child consumption.
An attached transport cannot provide that evidence. Never retry uncertain input.

An accessibility tree describes terminal text and selection. A cooperating
application must supply its own control identities, actions and focus. A missing
provider is not an empty control tree. Never infer buttons from terminal text.

### Command documents and live clients

`0.1.3` introduced documents, reattachment and the interaction controller.
Enable `document` to retain output at explicit command boundaries, before later
screen changes overwrite it. This is separate from searching the current grid.
Use `document::Options` to bound command count, retained bytes and individual
outputs. Missing evidence is not empty output. Treat exports as sensitive:
output can contain echoed secrets, and optional screen snapshots include scrollback.
`Document::search` returns a lazy iterator. Use `.take(n)` to limit results.
When importing a recording, inspect `document.gaps()`. `started_mid_command`
means the recording missed a command's start. `initial_state_unknown` means
the recording lacks the evidence needed to tell.

Call `session.set_document_capture(false)` before private output. This withholds
the whole active command. After `set_document_capture(true)`, the document
accepts only output it can verify against fresh plain text. Cursor motion or
formatting can make output unavailable. Screen snapshots stay off for the rest
of that document. A pause does not erase older entries, hide the live grid,
or pause a separate recording.

For durable history, open `document::Archive` with a trusted local path and
`document::ArchiveLimits`. Call `session.start_archived_document(options, &archive)`
instead of `start_document`. Keep the archive handle outside the session.
It queues command results without writing to disk on the parser thread.
Private commands, native snapshots, raw keystrokes and writer leases are excluded.
Output can still include echoed secrets. The database is not encrypted.

Check `archive.status()` for disk failures or queue exhaustion. A failure stops
capture on that archive, not the terminal. Call `archive.flush()` off the event
loop before shutdown. Only committed records survive an abrupt stop.
Reopen the archive and use `archive.page(0, 100)` to read retained records.
Pass the last cursor to read the next page. Retention applies across sessions
and restarts, not to each session separately. Clearing a live document does
not delete previously saved results.

With `session`, keep an `attachment::AttachmentRegistry` beside the host's
scheduler. Disconnect clients without dropping their sessions. Authorize a
client before issuing a writer lease. Validate the lease on every input event.
Use a separate `interaction::InteractionController` for each client and target.
Views are read-only. The host decides whether to open a link or access a
clipboard and delivers drag deadlines from `next_deadline()`.
After each writer change, send a new `Focus(true)` event before input.
If bracketed paste mode changes before approval, `DecidePaste` returns
`ReviewPaste` with a new token instead of sending bytes. Review it again.

```rust
# #[cfg(feature = "document")] {
use std::{num::NonZeroUsize, time::Instant};
use terminal_engine::{Session, SessionOptions, attachment::AttachmentRegistry,
    document, interaction::{InteractionController, InteractionEvent, InteractionTarget,
                            InteractionEffect, IgnoreReason}};

let mut session = Session::replay(SessionOptions::default())?;
let id = session.id();
session.start_document(document::Options::default())?;
let mut clients = AttachmentRegistry::<String, String>::new(NonZeroUsize::new(16).unwrap());
clients.insert(id, String::new());
let first = clients.attach(id)?;
let lease = clients.claim_writer(&first)?;
let mut controller = InteractionController::for_session(&session);
clients.disconnect(&first)?;

// The host keeps processing output even while no frontend is connected.
session.feed(b"\x1b]133;C\x07ready\x1b]133;D;0\x07\x1b[2J")?;
let history = session.stop_document().unwrap();
let hit = history.search("ready").next().unwrap();
let output = history.resolve(hit.reference).unwrap();
clients.publish(id, output.to_owned(), output.to_owned())?;
let second = clients.attach(id)?;
assert!(matches!(clients.sync(&second, None)?,
    terminal_engine::attachment::StateSync::Full { state, .. } if state == "ready"));
let result = controller.handle_with_lease(InteractionTarget::Session(&mut session),
    InteractionEvent::CommitText("stale".into()), Instant::now(), &clients, &lease)?;
assert!(matches!(result, InteractionEffect::Ignored(IgnoreReason::ReadOnly)));
# }
# Ok::<(), Box<dyn std::error::Error>>(())
```

The controller tracks held keys, extra pointer buttons and fractional
two-axis scrolling. Revoke input on the old controller before transferring
ownership. An observer can select and search without writing to the session.

For a persistent Unix host, use `serve --socket PATH` in a private directory.
Run `connect --socket PATH --attach UUID sync` for the full observation.
Pass its cursor as JSON with `sync --cursor JSON` to request subsequent changes.
Apply updates in order. Delete the top-level fields listed in `delta.remove`
when present, then replace the fields in `delta.set`. A full response replaces all state.
A stale cursor can require a full response and never grants input ownership.
Use `claim` on the new connection before sending input. Reconnection requires
the host to remain alive; it does not resurrect a terminated process.

The socket limits each request and response to 1 MiB. If the updates do not
fit, `sync` returns full state. If that also exceeds the limit, it returns
`response_too_large` without a cursor. Keep the previous cursor on error.
An oversized response does not undo an operation. Never retry uncertain input.

The host admits 64 clients and queues up to 16 requests per client.
Queued and active requests share an 8 MiB byte budget. Idle connections have
no deadline. After the first byte, a client has 60 seconds to finish a line.
The host allows 5 seconds to write a reply. Overload or timeout closes the
connection, not the session.

### Optional interfaces

Neither interface changes the dependencies of applications that use only
`terminal-engine`.

`terminal-engine-operations` shares `spawn`, `observe`, `send`, `wait`,
`delivery`, `interact`, `capture`, `diagnostics`, `resize` and `terminate` across interfaces.
Disable default features to embed the contracts and host execution alone.
Select `standalone` for an asynchronous `Client` with its own owner.
Select `cli`, `mcp`, `typescript` or `persistent` for individual adapters.
The executable requires `cli`. Its subcommands depend on the selected features.
`shared-io` enables the engine's sharded transport. The default enables all adapters
and `shared-io`. If the host already owns a `Scheduler`,
use `TerminalOperations` with that scheduler. Service sessions, dispatch requests,
and pass the same update batch to pending operations. Drop finished operations
to release their slots. The default limit is 128 pending operations.

`wait`, `capture` and `interact` expectations use the same `automation::Condition`
representation. For example, use `"exited"` or `{"geometry":{"columns":80,"rows":24}}`.
`send` and `interact` accept an optional revision guard. The owner checks it
before the first input, not when the request enters the queue.

For owned PTYs, inspect input receipts even if the result reports a later
failure. Use `delivery` to check a receipt. A receipt identifies a session
and admitted byte range, not permission to access the session. Do not replay
an interaction after a partial failure.

`Session::diagnostics()` reports owner work, exit and drain state, PTY worker,
queue pressure, byte counts and protocol evidence. It excludes text, command
arguments, paths and process names. `awaiting_activity` means the engine sees
no pending work. It does not mean that the shell is ready for input.
Use `Client::diagnostics().await` for the connection and `Renderer::fallback_diagnostic()`
for renderer decisions. Treat the full renderer error as local debug information.

Signal revisions count observations. Repeated program and progress reports can
advance them without changing the displayed state.

`capture` accepts a wait condition and returns status, snapshot and evidence.
It cannot send input. Check the condition and release evidence before using
a snapshot: a safety timeout is not an explicit release by the application.

Opcon defines the command contracts, including connection-local socket
commands. Inspect them with `schema --surface cli`, `schema --surface mcp`
or `schema --surface socket`. UniFFI calls the engine directly.

Use `manifest --surface cli` (or `mcp` or `socket`) to obtain a projected
contract and fingerprint. Save the trusted identity when generating your
client. Pass it as `--contract-pin JSON` or a JSON-line `contract` field.
Do not learn the expected identity from the server you are checking.
For MCP, put the contract in the call metadata, outside tool arguments.
Start `mcp --require-contract-pin` to reject missing pins as well as mismatches.
Compatibility never substitutes for a permission or a writer claim.

Grant `--allow document` separately for `document_start`, `document_history`,
`document_search`, `document_stop` and `document_clear`. Starting capture
requires `capture_consent: true` and explicit command and byte limits.
On a persistent socket, claim input before changing capture. Disconnecting
does not stop capture. History and search never appear in automatic updates.
Generate bindings with `typescript --surface cli`, `socket` or `mcp`.
`verifyTerminalContract` checks a received identity or manifest. CLI and socket
bindings export `terminalCall`. MCP bindings export `terminalMcpCall`.
Each helper adds the corresponding pin without serializing operation arguments.
Socket manifest discovery works without a local pin. This does not authorize
other requests or establish trust in the identity the server returns.
Use a lossless JSON codec for 64-bit revisions. The CLI uses `executable`
and `session`; MCP uses `program` and `id`. Exposure does not grant authority.

```sh
cargo run -p terminal-engine-operations -- --allow spawn batch <<'EOF'
{"tool":"spawn","arguments":{"executable":"/bin/echo","args":["ready"]}}
{"tool":"wait","arguments":{"condition":"exited","timeout_ms":3000}}
EOF
```

Use `repl` for interactive commands or `mcp` for a single trusted MCP client.
Sessions last only for the host process. Control operations require an explicit
grant. **Granting `spawn` permits arbitrary code execution as the host user.**
Operation permissions do not sandbox programs or isolate clients.

`terminal-engine-bindings` embeds a session in a Python process through UniFFI.
Use `diagnostics_json()` for content-free state. To opt into local semantic
history, call `set_semantic_timeline_capacity(n)` before reading
`semantic_timeline_json(after_revision)`. Do not log that history as diagnostics.
For remote exports, retain the `ArtifactManifest` and verify chunks with
`artifact_range`. An export still requires host history permission.
Use `Condition.from_json()` with the same condition format. Python observations
expose typed `intelligence` and revision fields. `send` returns an admission
receipt. Check the result's `failure` field after an interaction, even if
the call returned normally.
Use `interactive_controller()` for local input, `observer_view()` for a
separate read-only view and `start_document()` for opt-in command history.
With `--device`, `DeviceClient.target()` binds calls to one host and session.
Use that target for all lease operations. For local wheel installation, see
[distribution](docs/distribution.md).

Generate a language module with `bash crates/bindings/generate-bindings.sh python`
from a source checkout. Substitute `swift` or `kotlin` for other languages.
Run `bash crates/bindings/run-language-proof.sh swift` with `swiftc` installed.
The `kotlin` proof requires `kotlinc`, Java and `JNA_JAR` pointing to JNA.
Use `shutdown()` for terminal shutdown. Kotlin's `close()` releases the binding object.

Run `bash crates/bindings/run-python-proof.sh` to generate the module and run
the real PTY example in `crates/bindings/python/proof.py`. Call `shutdown()`
explicitly to close a session. Only one wait can be pending per session.
Output callbacks run on the owner thread and may contain sensitive data. Do not block or call back
into the session from a callback.

### Keep sessions alive across client disconnects

Start a local host in one terminal. Use a private directory owned by your
user (mode `0700`). The host can create the final directory.

```sh
cargo build -p terminal-engine-operations
target/debug/terminal-engine-operations --allow-control serve --socket "$HOME/.terminal-engine/host.sock"
```

In each client terminal, run:

```sh
target/debug/terminal-engine-operations connect --socket "$HOME/.terminal-engine/host.sock" repl
```

In the first client, enter `spawn --executable /bin/sh`, then `claim`.
In the second, use `list`, `attach --session UUID` and `observe`. Replace
`UUID` with the session ID. Only the input owner can send, resize or terminate.
To transfer control, enter `release` in the first client and `claim` in the
second. Detaching, switching sessions or disconnecting releases ownership.

The socket trusts clients under your user account. All clients share the
host's operation grants. A lease prevents competing input, not access to
terminal contents. Stopping the host closes its sessions. A host restart
does not restore running processes.

### Check PTY performance on Linux

Record each revision on the same machine with the same settings.
Use a new output file for each run.

```sh
cargo build --locked --release --example pty_scale
python3 scripts/pty-perf.py record --binary "${CARGO_TARGET_DIR:-target}/release/examples/pty_scale" --output before.jsonl
# After rebuilding the candidate:
python3 scripts/pty-perf.py record --binary "${CARGO_TARGET_DIR:-target}/release/examples/pty_scale" --output after.jsonl
python3 scripts/pty-perf.py compare before.jsonl after.jsonl
```

Comparison returns 1 for a regression and 2 for invalid or incomparable data.
Use this on demand, not as a timing gate on shared runners.

### Build and examples

Use Rust 1.96 or newer. Native sessions target Linux and macOS and require Zig 0.17.1, `curl` and `tar`. Install ncurses `tic` for embedded Ghostty terminfo with `pty`. Without it the engine uses `xterm-256color`. Cold builds fetch pinned Ghostty sources and Zig dependencies. `GHOSTTY_SOURCE_ARCHIVE` can point to the pinned archive and `GHOSTTY_ZIG_SYSTEM_DIR` to a prepared Zig package directory.
Set `ZIG_GLOBAL_CACHE_DIR` to an absolute path to reuse Zig's cache across
workspaces. Keep this cache separate from the pinned release inputs.

```sh
cargo run -p terminal-engine --example replay
cargo run -p terminal-engine --example live
cargo run -p terminal-engine --no-default-features --features render-cpu --example headless
cargo run --release --locked -p terminal-engine --features recording,recognition,persistence,automation --example ingest
cargo run --release --locked -p terminal-engine --features shared-io --example pty_scale -- dedicated 32
cargo run --release --locked -p terminal-engine --features shared-io --example pty_scale -- sharded 32
EGL_PLATFORM=surfaceless cargo run -p terminal-engine --features native-offscreen --example gpu
```

The `ingest` example measures parsing, views, frame updates, recognition and snapshots. Add `-- --timing` or `-- --memory` to run one group. Compare the same release profile, hardware and workloads. This does not measure PTY or presentation latency.

With `native-offscreen`, keep one `GpuRenderer` per view. Call `View::render_gpu`
for a frame lease or `capture_gpu` for readback. Continue servicing the owner
and honor each `gpu_deadline`, even while hidden. `View::set_gpu_font` and
`set_gpu_appearance` affect presentation only. The session owns the terminal
grid and PTY size. Scrolling, selection and search stay local to each view.

The default `shared-io` transport uses adaptive Mio shards. Each shard handles
both I/O and process supervision. Wake callbacks must not block: one blocked
callback stalls the whole shard.

For a dedicated I/O worker and supervisor per PTY, set `default-features = false`
and `features = ["pty", "png", "schema"]`. Cargo unifies features across
dependencies. If another dependency enables `shared-io`, use
`transport::with_backend(Backend::Dedicated, || ...)` around
the spawn to select dedicated workers for that session.

Selection is thread-local and does not move existing sessions. The sharded
backend grows the shard limit by one per 16 active PTYs, capped at available
parallelism or four, whichever is smaller. Workers start on demand.
Use `transport::with_shard_limit` to override placement for new sessions (1–64).

For example, run `pty_scale sharded 128 4` with four shards or omit the last
argument for adaptive placement. A limit of one runs a unified reactor.
The benchmark records zero for an unspecified limit.

`pty_scale` reports one JSON line per Linux run. It measures batched startup,
idle CPU over 100 ms, one interactive peer, concurrent probes, one busy peer,
half busy peers and all-peer bursts (NUL, printable and escape-heavy output).
Each burst is 64 KiB. Exit latency starts at the individual quit request
and ends at the scheduler's exit notification. Shutdown includes the whole
exit batch and owner teardown. CPU and memory exclude child processes.

Memory cases use fresh processes with 16 sessions each. Linux RSS includes allocator and shared-page effects. `accounted_bytes()` counts selected native allocations, view replicas, frame buffers and active recording storage. It is not an RSS estimate. A stopped recording belongs to the caller.

The `native-offscreen` feature requires native Linux x86_64 GNU, EGL, desktop OpenGL 4.3+, GBM, Fontconfig, FreeType and HarfBuzz. See the [native build guide](https://github.com/reyamira/terminal-engine/blob/main/crates/native/libghostty-vt-sys/README.md) for build and redistribution requirements.

The engine adapts Gizmo's terminal core and native bindings. Keep the original `UPSTREAM`, `LICENSE`, native notices, and `resources/ghostty/NOTICE.txt` with their sources. Bundled components retain their own licenses.

## Terminal intelligence

`Session::intelligence()` tracks reports automatically. To process events directly, import the types from `terminal_engine` instead of `terminal_intelligence`. Replace the standalone dependency when you migrate.

Use one `Intelligence` per session. Map terminal callbacks to `Event` values in stream order. Read a snapshot when `apply` returns `true`, or compare `revision()` before and after a batch.

`Intelligence::snapshot()` and `Session::intelligence()` both return `TerminalIntelligence`. Only the session sets `replay` and queries the foreground process. Use `Session::activity_intelligence()` to skip that query.

To keep a local semantic timeline, call `session.set_semantic_timeline_capacity(256)`
before processing output. Read `session.semantic_timeline(0)` and retain its
cursor for subsequent reads. This optional history can contain sensitive
reports. Its cursor is independent of frame and signal revisions. A retention
gap means evidence was lost. Native mode samples can combine changes within
one input batch.

Use `SignalCondition::IdentifiedCommandCompleted` for a command with start
and end evidence, `FreshPrompt` for a primary prompt marker, or
`ProgressCompleted` for an explicit normal 100% report. Clearing a progress
indicator, an idle screen and a process exit do not prove command completion.
An input-start marker can preserve a primary prompt. It cannot turn a
continuation prompt into a primary prompt.
Applications can supply false reports. These conditions never grant access.

```rust
use terminal_engine::{Event, Intelligence, ShellPhase};

let mut session = Intelligence::default();
for (phase, exit_code) in [
    (ShellPhase::CommandEnd, Some(7)),
    (ShellPhase::PromptStart, None),
] {
    session.apply(Event::Shell {
        protocol: terminal_engine::ShellProtocol::Osc133,
        aid: b"", redraw: None, click_mode: None,
        special_key: None, click_events: None,
        phase, exit_code, prompt_kind: None,
        command_reported: false, error_reported: false,
    });
}
let state = session.snapshot();
assert_eq!(state.shell.unwrap().phase, ShellPhase::PromptStart);
assert_eq!(state.last_command.unwrap().exit_code, Some(7));
assert!(state.process.is_none());
```

## What the snapshot means

- `shell` is the latest shell marker. `last_command` retains the most recent explicit command end and its revision until another end or a full reset. A prompt alone does not prove completion.
- `programs` contains up to 256 decoded OSC 7501 reports. Each report replaces its record. A missing app name inherits from the nearest ancestor. Clearing an ID clears its subtree. A new record evicts the least recently updated record when the table is full.
- `progress` tracks OSC 9;4 separately. `Acknowledge` clears completed and failed program reports, bells and notifications. It does not clear an active task.
- `Context` and `Agent` accept complete OSC 3008 and OSC 26 bodies, respectively. Omit the prefix and terminator. Discard truncated or cancelled sequences before calling `apply`. The library rejects bodies over 16 KiB.
- `Exited` is a process observation from the host, not a command result. A full reset preserves that observation and the execution context stack. Create a new instance when replacing a session.

Terminal reports are untrusted. Never use them as permission, verified identity, or proof that an action succeeded. Silence is not a status. The API does not request command lines. Display fields, paths and reported identifiers can still contain sensitive information.

Snapshots support Serde. Enable `schema` for `schemars::JsonSchema`.

## Terminal Engine code license

Licensed under either the MIT license or Apache License, Version 2.0, at your option.
