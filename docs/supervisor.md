# Keep live shells outside the application

Use the supervisor when shells must survive UI exits or device-service restarts.
The supervisor, not a checkpoint, owns the live PTYs.
Stopping the supervisor ends its sessions. A supervisor restart does not recreate those processes.

## Start the owner

Build from a source checkout:

```sh
cargo build --release --locked -p terminal-engine-remote --features device --bin terminal-engine-supervisor
```

Use the binary from Cargo's release directory.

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

## Grant a local application

Give each application its own key. Add its public ID to `local_apps` in the supervisor configuration:

```json
{
  "commands": [["/bin/sh"]],
  "lifetime": {"policy": "until_stopped"},
  "local_apps": {
    "APP_PUBLIC_ID": {"access": {"write": true, "history": false, "files": false}}
  }
}
```

Replace `APP_PUBLIC_ID` with the approved application's public ID.
Use `inspect DIR` to obtain the current local endpoint and session IDs.
Claim a writer lease after attachment. Do not treat the endpoint address as permission.

## Owner admission policy

The configuration accepts an optional `limits` object:

```json
{
  "commands": [["/bin/sh"]],
  "lifetime": {"policy": "until_stopped"},
  "limits": {
    "control_connections": 16,
    "pending_requests": 8,
    "local_apps": 64,
    "local_server": {"connections": 32, "auxiliary_streams": 4}
  }
}
```

These values are the defaults.
Control connections include incomplete handshakes.
Pending requests bound the authenticated controller queue.
Local apps bound the number of configured application grants.
`local_server` controls the independent local terminal listener.
Full pools reject new work.
Counts must be positive and fit the platform's channel limits.

Rust owners can use `Supervisor::prepare_with_limits` before launching commands.
`Supervisor::limits` and authenticated `inspect` responses report the effective limits.
Invalid settings fail before command launch in the CLI.
Settings do not approve apps, grant publication rights, or change session lifetime.
They do not impose child CPU, memory, or process quotas.

## Shutdown and crash limits

Use `stop DIR` for orderly shutdown.
An application disconnect does not stop the PTYs.
On macOS, process-group cleanup cannot cover PTYs that start new sessions.
The supervisor provides no equivalent crash-cleanup guarantee there.


## Related guidance

See [diagnostics and errors](diagnostics.md), [compatibility and stability](compatibility.md), and the [capability index](../README.md).
