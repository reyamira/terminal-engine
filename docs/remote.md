# Remote and container terminals

Use this path when a terminal runs on another machine or inside a container.
Choose an adapter for an installed SSH or container client.
Choose native remote sessions for authenticated replicas, writer leases, and reconnection.

## Choose a remote owner

| Need | Start path |
| --- | --- |
| Existing SSH, Docker, or Podman setup | [Process adapters](#process-adapters) |
| One authenticated host and client | [Native remote sessions](#native-remote-sessions) |
| Shared routing, approved applications, or enrollment | [Device service](device.md) |
| Shells independent of an application and device restart | [Supervisor](supervisor.md) |
| Export and state recovery | [Recording and recovery](recording-recovery.md) |

The engine does not connect to external peers until you configure and start that connection.
Pair only authorized machines. A writer can run commands as the host user.

## Process adapters

With `pty`, use `remote::Ssh` for OpenSSH or `remote::Container` for Docker
and Podman. Use `spawn` for an interactive session or pass the adapter's
`command()?` result to structured execution. Install the selected client
separately. OpenSSH requires an existing trusted host key. Remote commands
require POSIX shell quoting. By default the client ignores SSH configuration,
disables prompts and forwarding, and makes one attempt with a ten-second timeout.
Set `Ssh::policy` to change these choices. Only supply a trusted absolute
`config_file`: OpenSSH configuration can execute local commands. Agent forwarding
grants a remote host access to the agent while connected. Interactive login
can put secrets in the PTY input stream; avoid recording that input.
Container clients inherit their configured runtime and connection settings.
Resize delivery is asynchronous. Wait for the remote program to report its
new size before relying on the change.

The engine owns the local client process. Its exit status can indicate a
connection failure. Closing the local PTY does not guarantee that a remote
process stopped. Do not retry a command solely because a connection failed.

## Native remote sessions

`terminal-engine-remote` runs the PTY on the machine doing the work. It needs
neither SSH nor a hosted networking account. A client can leave and reattach
while the host stays alive. Stopping a standalone host ends its PTYs.
An embedded application retains its own sessions. A saved checkpoint
restores terminal state for replay, not a running process.

Native remote sessions negotiate a common protocol version and capabilities with
new peers. They also accept `terminal-engine/remote/2` peers with a limited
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
let mut view = terminal.replica().session()?.view()?;
terminal.claim().await?;
let (id, status) = terminal.send("pwd\n").await?;
terminal.resize(120, 40).await?;
let refresh = terminal.observe().await?;
if refresh.outcome == terminal_engine_remote::SyncOutcome::Full {
    view = terminal.replica().session()?.view()?;
}
let current = refresh.observation;
terminal.close().await?;
```

Use `target.sessions().await?` for discovery before attaching. Attachment
loads a replica, not writer authority. `observation()` reads the local copy;
`observe()` refreshes it first and returns `TargetObservation` with `outcome` and `observation`.
Use `watch()` for the next change. For recovery
across client crashes, save your own UUID before calling `input(id, bytes)`.
`send` generates an ID and keeps the last unconfirmed ID in `diagnostics()`.
Never infer command execution from an input acknowledgement.

`sync()` and `watch()` return `SyncOutcome`: `Full`, `Delta`, or `Unchanged`.
`Full` replaces the local `Session`, even when the host cursor is unchanged.
Rebind views, renderers, and event subscriptions to `replica().session()?` after `Full`.
`Delta` keeps the local session. `Unchanged` means no local state changed.
`resume()` and `reconnect()` also return this outcome.
Cancellable calls return `None` on cancellation, or `Some(outcome)` on success.
`Synchronizer` includes the outcome in `SynchronizationState::Synchronized(outcome)`.
Foreign clients receive `RemoteObservation.outcome` with the same three cases.

### Images on remote terminals

Only the session host resolves Kitty image files and shared-memory names.
For trusted local producers, set `Launch.options` with `SessionOptions::with_image_policy` on that host.
Shared memory permits reads and unlinking on the host. Connecting a viewer does not enable this permission.

Peers negotiate image delivery separately from ordinary terminal output.
The host associates decoded pixels with the output that acquired them.
The viewer uses those pixels, not a file or shared-memory object on the viewer's machine.
Inline Kitty data still travels in ordinary terminal output and requires no extra grant.
Each connection must support image transfers, including local connections through a broker or publisher.
Older connections receive the original terminal output without the separate pixels.
For those connections, configure the producer to send inline images.

The host prefers a recent compatible image that the viewer has already received.
For small changes, it sends a patch without compressing the full image.
Each receiver checks the content hash before caching an image. Reusing the same immutable pixels does not require another hash.

The sender compares transmission savings with measured compression and estimated decompression time.
It measures local decompression on at most 32 KiB, spread across the payload.
This estimates receiver work without a full-image decode probe or extra wire messages.
For larger payloads, it checks actual savings after compression.
It uses the selected QUIC path's measured bandwidth estimate when available.
Otherwise, it uses the congestion window divided by the measured round-trip time.
This gives an upper bound, not a measurement of delivered image throughput.
Loss and protocol overhead can reduce the actual rate.
It waits for QUIC acknowledgement feedback before using either value.
Neither source counts buffered writes as delivered bytes or includes application idle time.
If neither estimate is available, it compresses the payload and sends the smaller representation.
Both compressed and uncompressed images use the same negotiated protocol.
If an update exceeds the image transfer budget, the host uses a checkpoint instead of incomplete deltas.

The registry pins below use published version `2.4.0`.
For unreleased features, use matching path dependencies from this checkout.

```toml
[dependencies]
terminal-engine = "=2.4.0"
terminal-engine-remote = "=2.4.0"
```

Direct PTY connections need no optional remote features.
Optional features:

- `driver` runs a remote attachment without blocking the UI event loop. Add `device` for broker connections.
- `directory` includes `device` and the directory database.
- `device` enables device services without the directory database.
- `blobs` enables streaming exports independently.

### Integrate a UI event loop

Use `TargetClient` for an async owner. For a synchronous window loop, enable `driver` instead.
Install a nonblocking wake callback. On notification, service updates on the replica's owning thread.
Replace local views after a full sync. Reset pointer capture, held keys and paste approval on a new grant or view.

Keep clipboard access and approval in the frontend. Send structured mouse, focus and paste input only to peers that support it.
The host encodes input for its current terminal modes. Do not downgrade a rejected paste to raw bytes.
If paste mode changes, request a new review instead of reusing the previous approval.

Queue admission is not delivery. Retain the input UUID until you have delivery evidence.
If a request outcome is uncertain, query its receipt. Never repeat the input based on missing evidence.
Reconnect read-only and claim the writer explicitly. A disconnected pane may still show its last local frame.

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
These commands use Cargo's default output directory. If you set `CARGO_TARGET_DIR`, use that directory instead.

```sh
cargo build --release --locked -p terminal-engine-remote -p terminal-engine-operations --features terminal-engine-operations/remote
target/release/terminal-engine-remote keygen device.key
```

On the host, replace `CLIENT_PUBLIC_ID` with the client's ID in `host.json`:

```json
{
  "key": "device.key",
  "peers": {"CLIENT_PUBLIC_ID": {"write": true, "history": true}},
  "commands": [["/bin/sh"]],
  "history": true
}
```

Run `target/release/terminal-engine-remote serve host.json > endpoint.json` on the host.
Copy only `endpoint.json` to the client. Verify its host ID. Keep each private
key on its own machine. The direct addresses in the file must be reachable.

```sh
target/release/terminal-engine-operations remote --key-file device.key --endpoint-file endpoint.json list
target/release/terminal-engine-operations --allow claim --allow send remote --key-file device.key --endpoint-file endpoint.json --attach UUID --claim repl
```

Replace `UUID` with the listed session ID. Use `remote ... batch` for JSON
lines or `remote ... mcp` for MCP. The client grants do not override host
policy. The Rust API also supports live revocation with `Server::set_access`.
For Python, use the [native SDK](python.md). To generate it from a source checkout, run
`bash crates/bindings/generate-bindings.sh --remote python`.

Direct mode disables relays and public endpoint lookup. For a self-hosted
[Iroh relay](https://docs.iroh.computer/concepts/relays), set `"relays":
["https://relay.example.org"]` on the host. Supply `--relay https://relay.example.org`
on the client. Explicit routes must use configured relays. Iroh can learn
additional routes from peers. Enforce strict relay destinations with network
egress controls. Refresh direct address files after address changes when no
configured route remains usable.

Relay-enabled endpoints use a 2-second keepalive interval
and a 6-second idle timeout for direct paths. This costs extra idle traffic
but gives QUIC time to switch to a working relay within the 10-second request
deadline. Switching paths preserves the connection and writer grant. It does
not guarantee delivery. If a write is uncertain, check its receipt instead
of repeating it. Direct-only endpoints keep Iroh's default timers.

For opt-in faster failover, use `Network::bind_with_fast_failover()` on both
endpoints with configured relays. It uses Iroh's supported per-path settings:
500 ms per-path keepalives and a 1.5-second direct-path idle timeout.
The relay idle timeout, connection idle timeout, route restrictions and direct-only defaults stay unchanged.
This requests four times as many idle per-path keepalives as normal relay mode.
Traffic depends on open paths, acknowledgements and retransmissions. Shorter timers
also make direct paths more sensitive to loss or pauses. Choose this policy only
when those costs are acceptable.

Pass the endpoint to `Client::connect_on` or `Server::on_shared_endpoint`.
The owner must retain it and close it after shared clients and servers stop.
This changes transport timing only. It does not reconnect, reclaim a writer,
retry application commands or replay input. Keep checking receipts after uncertain writes.

### Set connection budgets

Use `Server::bind_with_config` with `ServerConfig` to select trusted listener budgets.
Shared endpoints support `Server::on_shared_endpoint_with_config`.
Device endpoints support `Server::on_endpoint_with_config`.
`Server::config()` reports the effective values.

Defaults remain 32 connections, four auxiliary streams per connection, and 16 publishing applications.
Connections include incomplete handshakes.
Auxiliary streams do not consume the separate ordered command stream.
The default handshake deadline is 10 seconds.
The default reply-send deadline is 30 seconds.
Idle commands and watches do not expire because of these deadlines.
All budgets must be positive; deadlines must fit the platform clock.
Admission arithmetic must not overflow.
Larger budgets do not change grants, consent, writer ownership, or frame limits.

For standalone `serve`, add a `server` object to the host configuration:

```json
{
  "server": {
    "connections": 64,
    "auxiliary_streams": 8,
    "providers": 16,
    "handshake_timeout": {"secs": 15, "nanos": 0},
    "reply_timeout": {"secs": 45, "nanos": 0}
  },
  "report_config": true
}
```

Omitted fields retain their defaults.
`report_config` prints effective server and host budgets to standard error.
Standard output remains the endpoint address.
Standalone host settings also accept `owner`, `history_output_bytes`, and `recording_limits`.
Capture permissions remain separate from retention budgets.

Use `Client::connect_with_config` and `ClientConfig` to select client deadlines.
Candidate routes and shared endpoints have corresponding `*_with_config` constructors.
`Client::config()` reports the effective values shared by its clones.
`request_timeout` bounds command queue admission and non-subscription exchanges.
Subscription setup has a deadline, but waiting for a change does not.
`reconnect_timeout` bounds all replacement attempts after queue admission.
`dial_timeout` bounds each handshake, negotiation, and attachment restoration attempt.
The total replacement deadline can stop an attempt earlier.

For optional transfers, configure `"files": {"root": "/srv/share", "max_bytes": 10485760}`
and grant `"files": true` to selected peers. Use a dedicated private directory.
`Client::upload` and `Client::download` accept single file names. They do not
replace existing files. File grants do not sandbox a shell with write access.

In Rust, use `Client::call` with `List`, `Attach`, then `Claim` for input.
Use `Replica::sync` followed by `Replica::watch` until `is_complete()`.
These methods return the same `SyncOutcome` as `TargetClient`.
After `Full`, rebind session-derived handles to `replica.session()?`.
The host sends ordered changes or a full snapshot after a gap. A reconnect
restores the attachment, never the writer grant. Keep the UUID of each input.
After an uncertain write, query `Receipt` rather than sending again. Missing
evidence does not mean the command failed. The host tracks up to 4,096 inputs
across all sessions. A pending durable receipt keeps its slot until the host
queues the final update. If all slots are pending, new submissions return
`Busy`. Never reuse an input ID, even after eviction. The receipt records
PTY delivery, not child consumption.

By default, replacement dials share one 10-second budget after acquiring the command lock.
Each dial defaults to a 3-second limit. Route count does not multiply the total budget.
Cancelling replacement closes its unfinished transport and leaves the client disconnected.
A later safe read can reconnect. Cancelling a queued call does not cancel the active call.
Closing a client interrupts replacement, queued calls, and active watches.
Closing a shared client does not close its caller-owned endpoint.

For an on-demand Linux fault workload, run:

```sh
bash scripts/remote-faults.sh
```

The runner needs `unshare`, `ip`, and `nft`, with unprivileged user namespaces enabled.
It refuses the parent network namespace and requires a loopback-only namespace.
It uses temporary identities and real PTYs, without external peers or services.
It tests three UDP interruptions, an expired connection, eight-candidate retry exhaustion,
and `SIGKILL` during client and host watches. It checks child-reported effects,
saved receipts, writer exclusion, cancellation, and clean host restart.
The runner also checks lost acknowledgements, exact-predecessor replacement,
and auxiliary-stream capacity recovery through the focused recovery tests.

The process workload uses a test-only one-second QUIC idle timeout and 100 ms keepalives.
Its three short interruptions last 60 ms each. These values do not change production defaults.
The workload checks local fault contracts, not WAN latency, memory budgets, or disk exhaustion.
The retry-budget check repeats one address eight times; it does not test route diversity.
Host restart loses live PTYs and in-memory receipts. Unknown evidence never authorizes input replay.

`Client::negotiated_protocol().await?` reports implementation support, not
permissions. Legacy peers do not advertise optional blob streams. For network
changes use `network_change()`; on platform wake use `resume()`. To replace
the route explicitly, call `reconnect_via` with the same peer ID. Subscribe
to `subscribe_route_health()` again after the connection ends. Path migration
does not require a new claim. A replacement connection does.
Iroh 1.7 tracks multiple paths and selects one for application data.
Its default policy prefers direct paths and uses relay paths as backups.
The engine does not stripe terminal traffic or duplicate writes across links.

Use `Client::subscribe_continuous_route_health()` for a status display that must survive reconnects.
Keep `subscribe_route_health()` for a single connection. A watch receiver can coalesce changes.
For transitions, subscribe to `Client::subscribe_transport_events()` before initiating recovery.
If the receiver reports lag, refresh the current state rather than inferring missed events.
Use `Client::path_stats()` for numeric path counters without address or endpoint identifiers.
Compare counters within one path lifetime. A new connection is not a continuation of its predecessor's counters.

`Network::bind_with_policy` and the protocol, execution, workspace and device variants accept `NetworkPolicy`.
`FailoverPolicy::Default` preserves normal timing. Select `Fast` only after measuring both interruption and idle traffic.
Custom timing changes transport behavior, not writer permissions. `Client::restore_direct` reports whether a direct path was selected
within the supplied budget. It does not force a replacement or guarantee that the path stays available.
Use `follow_network_changes` for platform change and wake notifications rather than polling.

### Recovery ownership

Use `mobility::Synchronizer` to follow a target replica. Use `recovery::Controller` to track outstanding input
and recover one attached native client. Give a single owner responsibility for reconnecting that client.
Keep its input IDs until the application has resolved their outcomes. An unknown receipt is not permission to resend.
Only request `claim_writer()` after explicit approval. A replacement must not regain a previous writer lease.
Recovery cannot resurrect a dead process or restore an expired export. See [supervisor lifetime](supervisor.md)
and [private relay operations](relay.md).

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

Run `cargo perf-run -p terminal-engine-remote --example remote_perf`
for a local QUIC echo and reconnect measurement. It does not measure WAN latency.
Add `-- --quick` for a small workload. On Linux, `-- --quick --route-change`
compares normal and opt-in fast failover through a local relay. Each mode runs
with and without an explicit network-change notification. It requires `unshare`,
`ip` and `nft`. The experiment blocks UDP only inside its private network namespace.
It checks connection identity, writer continuity, exact echoed bytes and receipts
without replaying input. Direct and relay paths must both exist before the fault.
With 33 echoes per phase, p99 is the largest sample.

A private-loopback quick run measured these times for both notification modes:

| Policy | Relay selected | First fault echo |
| --- | --- | --- |
| Normal relay mode | 6.00 s | 6.08 s |
| Opt-in fast failover | 1.50 s | 1.58 s |

All four cases retained the connection and writer, with unchanged receipt ranges
and exact echoes. Normal mode returned to direct routing in about 28 ms.
Fast mode kept serving through the relay; direct recovery was not observed
within its two-second observation window. Faster fallback does not promise faster
direct recovery. These measurements do not include idle traffic byte counts.
One fault per mode on one machine does not establish WAN recovery times.

Add `--sustained` to keep input, output watches, and receipt checks active during
the route change:

```sh
cargo perf-run -p terminal-engine-remote --example remote_perf -- --quick --route-change --sustained
cargo perf-run -p terminal-engine-remote --example remote_perf -- --quick --route-change --sustained --notified-only --restore-secs 70 --idle-ms 7000
cargo run --manifest-path scripts/patchbay/Cargo.toml -- --require controlled --quick --rounds 2
```

Use `--fault client-send` or `--fault server-send` with `remote_perf` to isolate one direction of UDP loss.
Idle counters include all IP traffic in the private namespace, including probes and relay TCP.
They do not measure per-session bandwidth or physical link overhead.
Measure direct restoration separately from relay selection. A working relay can carry input long before the direct path returns.
Patchbay's `controlled` cases move an active writer and observer between NATs during a verified file transfer.
For deployment and rollback procedures, see [private relay operations](relay.md).

The sustained `remote_perf` workload uses the same private, loopback-only network namespace and local relay.
It sends numbered 4 KiB frames at an offered rate of 200 frames per second.
The producer submits each input once and waits for acceptance before submitting
the next input. A concurrent consumer checks ordered output and each delivered
receipt. A bounded queue holds up to 16 accepted frames while the consumer checks another.
Transport stalls reduce the achieved rate; the experiment does not replay input.
The non-quick workload uses 64 KiB frames at the same offered frame rate.

The quick run checks four frames before blocking UDP, at least 33 frames while
UDP remains blocked, and at least 33 frames after restoring UDP. It also observes
direct recovery for up to two seconds. Frames count toward a phase only when
their input submission starts in that phase. Each frame carries a sequence number
and sequence-dependent payload. Receipt ranges must remain contiguous. The final
sync must contain no extra output. Host writer authority, connection identity,
and the pre-fault receipt must remain unchanged.

A private-loopback sustained quick run measured:

| Policy | Notification | Relay selected | First fault frame | Frames | Elapsed | Echo MiB/s |
| --- | --- | --- | --- | --- | --- | --- |
| Normal | None | 6.005 s | 6.085 s | 70 | 6.426 s | 0.04 |
| Normal | Explicit | 6.000 s | 6.080 s | 70 | 6.437 s | 0.04 |
| Fast | None | 1.500 s | 1.580 s | 439 | 3.766 s | 0.46 |
| Fast | Explicit | 1.501 s | 1.581 s | 438 | 3.776 s | 0.45 |

All four cases passed ordered-byte, no-replay, delivered-receipt, connection,
and host-writer checks. Normal mode selected direct paths about 113 ms after
UDP restoration. Fast mode continued through the relay for the two-second
recovery window. Frame counts differ because recovery observation keeps traffic
active. Throughput includes the fault stall and is not a link-capacity comparison.
These local results do not establish WAN behavior or measure idle traffic.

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

## Workspace exchange

Use `Network::bind_workspace()` on both devices to exchange one [workspace](workspaces.md).
This endpoint accepts only `terminal-engine/workspace/1` and `terminal-engine/workspace-sync/1`.
It does not serve terminals, execute tasks or enroll devices.
Use a trusted pairing channel to confirm each peer ID.
Choose peers allowed to read the entire workspace, including session IDs and custom metadata.

1. Retain the same common snapshot on both devices. For first import, agree on `Snapshot::absent(id)`.
2. On each device, prepare `workspace::exchange::Exchange::new(peer_id, &common, &current, limits)`.
   Get `current` from `store.export_workspace(id)`. On a new receiving device it represents absence.
3. On the listener, call `exchange.accept(incoming)` for the chosen connection from `endpoint.accept().await`.
   On the other device, call `exchange.connect(&endpoint, address).await`.
4. Inspect each returned snapshot before calling `store.import_workspace(&common, &incoming, local_owner)`.
   Keep the old baseline until both sides have accepted the same result.

The peers compare the baseline digest before sending workspace contents.
Each exchange has a 15-second deadline including authentication, but not waiting for a connection.
A mismatch, denial or interruption cannot mutate the catalog. Transport success does not
mean the other application accepted the changes. Resolve conflicts explicitly.
Never put credentials in application metadata.

## Share an existing session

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

## Device services and independent owners

See the [device guide](device.md) for enrollment, application keys, publication, private directories, and optional infrastructure.
See the [supervisor guide](supervisor.md) for live process ownership across application exits.

## Related guidance

See [diagnostics and errors](diagnostics.md), [compatibility and stability](compatibility.md), and the [capability index](../README.md).
