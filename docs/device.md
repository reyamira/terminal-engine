# Shared device service

Use this path for one local broker shared by applications and remote hosts.
For direct host/client setup without a broker, start with [remote sessions](remote.md).
For independent PTY ownership, use the [supervisor](supervisor.md).

## Start with separate identities

Use a private device state directory and a separate key for each application.
Approve the application's public ID before connecting it.
Never distribute device or controller private keys to applications.

## Shared device service (optional, Unix)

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

Run `sharing SESSION_UUID` in the owner panel to review the current inbound grants.
This includes device-wide grants, grants scoped to this session and guest control requests.
It excludes expired grants, unredeemed invitations and applications. Write access is not
a writer lease. Use `active` to inspect connections separately. The owner control API
returns `device::registry::Sharing` for `{"op":"sharing","session":"SESSION_UUID"}`.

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
Revocation also cancels application calls waiting for broker capacity.
`diagnostics` shows local counters.

## Coordinate owner views

Use `DeviceClient::device_report()` with the owner key for one complete `DeviceReport`.
The report separates pending consent, approved grants, guests, expiry and revocation.
Its `presence` contains current authenticated inbound terminal connections, not saved contacts.
Its `discovered` contains private address candidates, not authorization or proof of reachability.

Pass the previous report to `watch_device_report(&report)` to wait without polling.
The cursor detects changes between calls. Notifications cause a complete current read.
Reports wait until durable enrollment changes and their live grant effects finish.
Device revocation also waits for revoked peer cleanup before the owner operation completes.
Grant expiry uses a deadline. Dropping the watch cancels its connection and releases its request slot.
Watches use application capacity, so they cannot occupy the owner's administrative pool.
Applications cannot read or watch owner reports.

Embedded callers can use `Discovery::watch()` for complete private address snapshots.
It includes the initial view and handles notification lag without caller resubscription.
`Server::subscribe_active()` notifies embedded hosts of connection and attachment changes.
Subscribe before reading `Server::active()`. A notification requires a fresh read.

These views use existing authenticated RPC and local event channels.
Iroh Gossip offers topic broadcasts and swarm membership, not this service's per-peer consent decisions.
It would add a protocol listener, bootstrap peers and separate authorization rules without replacing those decisions.
The service therefore keeps direct authorized reads and bounded watches. No Gossip service or new mandatory service is required.

## Authorize applications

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

After a daemon restart, Rust applications can call `DeviceClient::replace_local_addr(address)` with the new trusted loopback address. Existing calls keep their original endpoint. The method never repeats a request. Notify the mobility driver's recovery signal to refresh its replica.

Owner administration has separate capacity from long-running terminal watches.
Keep the cursor returned by `sync` or `watch` intact. A change between a
visible-only screen and full history requires a new snapshot. The host selects
it automatically. An application must discard the previous screen on replacement.

## Owner admission policy

The `serve` configuration accepts separate `admission` and `server` objects.
Omitted fields keep the current defaults.

```json
{
  "admission": {
    "local_requests": 64,
    "owner_requests": 8,
    "pair_requests": 8,
    "registry": {"invitations": 128, "guests": 32}
  },
  "server": {"connections": 32, "auxiliary_streams": 4, "providers": 16}
}
```

Local requests include long-running application watches.
Owner requests use a separate pool, so application watches cannot consume owner capacity.
Pair requests bound enrollment work and its queue.
Full pools reject new work instead of creating an unbounded queue.
All counts must be positive and fit the platform's channel limits.

Registry limits apply to new invitations and guest admission.
Expired invitations and guests release capacity.
Lower limits do not revoke existing grants.
Failed guest admission does not consume its invitation.
The private registry retains its separate 16 MiB storage bound.

The owner-only `status` response reports effective `admission` and `server` values.
Rust owners can use `Device::admission_limits` and `Device::server_config`.
For offline registry users, use `Registry::open_with_limits` and `Registry::limits`.
These settings never grant access, change consent, or restore a writer lease.

`server.handshake_timeout` and `server.reply_timeout` accept durations as `{"secs":10,"nanos":0}`.
Defaults are 10 seconds and 30 seconds, respectively.
Reply timeouts bound completed-response delivery, not idle watches.

An app identity proves possession of its key, not the name of the executable.
Use a separate OS account or sandbox for the service if apps are untrusted.
Never give apps access to `owner.key`, `device.key` or the registry. File
permissions alone cannot isolate processes running as the same user.
Credential readers reject symlinks, hard links and files with group or other permissions.

## Publish sessions from separate local processes

Run one device service. Give each publisher its own key and a separate
owner-approved `Control::SetPublisher` grant (`grant publisher ID` in the panel).
Client approval alone does not permit publication. Never copy the device key
to an application. A device accepts 16 publishers by default.

Give `DeviceClient::publish` an `Arc<Host>` and an explicit selection from
`publishable_sessions`. Keep the returned `Publication` alive. Each publisher
uses one authenticated local connection for up to 256 sessions. The device
routes terminal streams back over it, without opening an application listener.
If the connection ends or shared membership changes, publish again explicitly.
Keep pumping embedded owners until `Publication::shutdown` finishes.

For local publisher capacity, use `DeviceClient::publish_with_config` with a `ServerConfig`.
`Publication::config` reports that local policy.
The device's separate `server` policy still controls its admission.
The default local stream capacity is 192; it derives from connections and auxiliary streams.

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

For Python, use the [native SDK](python.md). To generate it from source, run
`bash crates/bindings/generate-bindings.sh --device python`.

## Private session directory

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

To follow several approved machines, pass one to eight distinct host IDs to
`DeviceClient::discover_sessions(&hosts)`. Use `futures_util::StreamExt::next`
to receive updates as each host responds. The stream does not scan for hosts.

- `Current(entry)` replaces one host's complete visible set. `entry.references()`
  gives stable workspace references, not access rights.
- `Expired(host)` removes that host's view before a fresh authorized lookup.
  If you pause the stream, still discard entries at their exclusive expiry.
- `Unavailable { host, error }` removes the view and stops that host's watch.
  Other hosts continue. Start a new stream to retry after fixing the route or grant.

Drop the stream to cancel all exchanges. The stream runs no background workers.

The service transfers signed Iroh Docs records over authenticated device RPC.
It does not expose a general Docs, Gossip or Blobs listener. Each device shares
one private `directory.redb` cache across applications. The directory excludes
terminal contents, credentials, paths and titles.

Only the owner can request `{"op":"cached_directory","host":"HOST_ID"}`.
This last-known view can outlive a remote change until the next refresh or
expiry (at most two minutes). A denied refresh clears the cached record.
The service never uses cached entries for access decisions or as a fallback.
Backups exclude the cache. Key rotation discards it.

## Offline backup and recovery

Stop the service before `backup DIR NEW_BACKUP`, `rotate DIR NEW_BACKUP` or
`recover DIR BACKUP`. These are `terminal-engine-device` subcommands.
Protect backups as private keys. Rotation changes the public identity;
revoke the old ID and approve the new one on other hosts. Recovery restores
device identity and contacts, not old approvals or invitations. Reapprove
apps and clients. Restarting the host does not restore running processes.

The service rejects malformed authorization stores without repairing them.
Current invitations must retain their guest role and revocation generation.
Duplicate identity entries are rejected instead of replacing earlier grants.
Version 1 stores keep their migration path. Stores from 0.9 remain readable.
If a store is damaged, stop the service and use a known private backup with `recover`.
Recovery requires new approvals; do not remove authorization fields to make a store open.

## Optional private infrastructure

For `relays`, list URLs such as `["https://relay.example.org"]`.
Use `files` to configure a [private file root](remote.md#set-connection-budgets).
Discovery defaults to a private in-memory directory. With `discovery`, set `discovery.mdns` to `true` only on
trusted LANs. Set `discovery.dns` to your DNS origin and `discovery.publisher`
to your own pkarr URL for signed relay publication. No public lookup is required.
Use `discover` to inspect addresses; `remember` saves a verified host.

For managed deployments, use `terminal-engine-device relay manage --help`.
See [private relay operations](relay.md) for staging, certificate renewal, health checks and rollback.
The following commands run a relay directly, without deployment management.

With `relay-server`, prepare a private TLS relay configuration in `relay.json`:

```json
{
  "enabled": false,
  "http_bind": "127.0.0.1:8080",
  "https_bind": "127.0.0.1:8443",
  "certificate": "relay.crt",
  "private_key": "relay.key",
  "approved": []
}
```

PEM paths resolve relative to `relay.json`. Protect the private key and check
the configuration without opening listeners:

```sh
chmod 600 relay.key
terminal-engine-device relay check relay.json
```

The check does not validate DNS, certificate trust, expiry or port availability.
Add approved endpoint IDs and set `enabled` to `true` before starting the relay:

```sh
terminal-engine-device relay serve relay.json
```

The process prints JSON health on startup, after each reload, and on `SIGUSR1`.
Health includes actual bound addresses, the applied generation, endpoint count and running state.
It excludes keys and endpoint IDs. HTTPS `GET /healthz` provides the upstream network liveness probe.
Neither report checks external reachability, certificate trust, expiry or terminal permissions.
The HTTP listener only serves the captive-portal probe.

After replacing the JSON or TLS files, send `SIGHUP` to the relay process:

```sh
kill -HUP RELAY_PID
kill -USR1 RELAY_PID
kill -TERM RELAY_PID
```

Reload rereads the same configuration path and both PEM files.
Write complete files before sending the signal. Relative PEM paths stay relative to the configuration file.
Malformed configuration, missing files, excessive file sizes, insecure key permissions and mismatched TLS keys are rejected.
Rejected changes leave the current generation, listeners, certificate and admission policy intact.
Listener changes require a restart. Reload cannot disable the relay; use `SIGTERM` or `SIGINT`.
Shutdown requests upstream graceful shutdown, then stops and joins its isolated runtime to close all client and handshake tasks.

TLS rotation and allowlist additions preserve existing connections.
New TLS handshakes use the new certificate after a successful reload.
Removing an approved ID drains and restarts the upstream relay on the same sockets.
All relay clients must reconnect after this change, including clients that remain approved.
Each live relay owns an isolated runtime thread.
Removal stops and joins the old runtime before reload completes, including detached upgraded handshakes.
No old-generation task can register a connection after a successful removal.
Successful reload reports include `reconnect_required`; rejected reload errors go to stderr.
For embedded services, use `device::relay::LiveRelay::{start,reload,health,wait,shutdown}`.
Await reload and shutdown to completion. Dropping a reload during a drain can leave the relay stopped.

A relay drain closes relay connections, not host PTYs. QUIC can recover after relay registration returns.
If the terminal connection fails, call `Client::reconnect` to restore its authenticated attachment.
Reconnection does not restore the writer lease or repeat input. Sync the existing `Replica`, query uncertain
input receipts, then claim explicitly before sending new input. TLS rotation alone preserves the active terminal connection.

This example binds only to loopback. For remote clients, select reachable interfaces,
apply firewall rules and use a trusted certificate. Relay admission does not grant terminal access.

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

## Related guidance

See [diagnostics and errors](diagnostics.md), [compatibility and stability](compatibility.md), and the [capability index](../README.md).
