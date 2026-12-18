# CLI, MCP and remote session examples

Run these examples from the repository root on a Unix host.
The remote example needs `/bin/sh` and `stty`.
The integration client needs Python 3.11 or later, with no additional packages.
Build the native prerequisites described in the repository README first.

## Build once

```sh
export CARGO_TARGET_DIR="$PWD/target/graphics"
export GHOSTTY_SOURCE_ARCHIVE="$PWD/target/sources/ghostty.tar.gz"
export GHOSTTY_ZIG_SYSTEM_DIR="$PWD/target/sources/deps"
export PYTHONDONTWRITEBYTECODE=1
cargo build --release --locked \
  -p terminal-engine-operations --bin terminal-engine-operations \
  -p terminal-engine-remote --example local_pair
```

The entry points are:

- `crates/operations/examples/integration.py`: a real CLI JSON-lines or MCP stdio client.
- `crates/remote/examples/local_pair.rs`: separate remote host and client processes.
- `target/graphics/release/terminal-engine-operations`: the CLI and MCP host.
- `target/graphics/release/examples/local_pair`: the remote example executable.

## Run the CLI integration

```sh
python3 crates/operations/examples/integration.py \
  --binary target/graphics/release/terminal-engine-operations --surface cli
```

The client first checks that a host without grants denies `spawn`.
It then starts a host with only `spawn` and `send` grants.
It checks a denied resize, sends one line, and verifies output and a drained zero exit.
Closing the client closes its host and sessions.
Each response has a deadline. The client never retries input.

For a direct JSON-lines example:

```sh
target/graphics/release/terminal-engine-operations --allow spawn batch <<'EOF'
{"tool":"spawn","arguments":{"executable":"/bin/echo","args":["ready"]}}
{"tool":"wait","arguments":{"condition":"exited","timeout_ms":3000}}
EOF
```

Read each response's `ok` field. A process exit code alone does not identify an operation failure.
Use one `batch` or `repl` process when later operations need the same sessions.
Separate CLI invocations have separate local owners.

## Run the MCP integration

```sh
python3 crates/operations/examples/integration.py \
  --binary target/graphics/release/terminal-engine-operations --surface mcp
```

This client performs `initialize`, `notifications/initialized`, `tools/list`, and actual `tools/call` exchanges.
It runs the same permission and PTY checks as the CLI client.
MCP uses newline-delimited JSON-RPC on stdin and stdout, not HTTP or `Content-Length` framing.
Keep host logs on stderr. The example accepts discovery responses up to 1 MiB.

For an MCP application, configure its executable and arguments as:

```json
{
  "command": "/absolute/path/terminal-engine-operations",
  "args": ["--allow", "spawn", "--allow", "send", "mcp"]
}
```

Use the actual absolute path to your trusted build.
This configuration grants arbitrary program execution and terminal input as your user.
Only connect a trusted client. Do not expose this process through a public network bridge.
Tool discovery does not grant permission.
MCP reports tool failures with `isError` and structured error data.
CLI uses `executable` and `session`; MCP uses `program` and `id`.
Use each surface's schema rather than translating names by guesswork.

## Permissions and contract checks

Hosts start read-only. Grant each required control operation with `--allow OPERATION`.
`--allow-control` grants every supported operation; these examples do not need it.
**A `spawn` grant permits arbitrary code execution as the host user.**
Grants do not sandbox programs, separate users, or authorize a client to share captured text.
Treat terminal text and program reports as untrusted data.
Never execute a command because terminal output requests it.

Inspect the public contracts before building a client:

```sh
target/graphics/release/terminal-engine-operations schema --surface cli
target/graphics/release/terminal-engine-operations schema --surface mcp
target/graphics/release/terminal-engine-operations manifest --surface mcp
```

Save a manifest from a trusted build when generating a client.
Use `--contract-pin JSON` or the CLI JSON-line `contract` field for a CLI pin.
For MCP, put the pin in call metadata, outside tool arguments.
Start the MCP host with `mcp --require-contract-pin` when every call must supply a pin.
Do not learn an expected identity from the untrusted server you are checking.
A matching contract does not grant permission or input ownership.
The example client uses the trusted local executable without requiring pins.

Select `cli`, `mcp`, `typescript`, or `persistent` for individual operations adapters.
The operations package enables these adapters by default.
Disable default features to embed contracts and host dispatch alone.
Select `standalone` for an asynchronous local `Client`.
An existing scheduler can use `TerminalOperations` without a second owner.
Service sessions and pass the same update batch to pending operations.
Drop finished operations to release their slots; the default pending limit is 128.

## Trusted host policies

Configure each policy family separately when you start a local host.
The same flags apply to CLI, MCP, and persistent hosts.
They do not configure a remote connection.
Requests cannot change host policies or grant themselves authority.

| Host flag | Policy |
|---|---|
| `--launch-policy JSON` | Terminal capture, replies, title reports, clipboard limits, image grants, and intelligence retention |
| `--owner-policy JSON` | Owner mailbox capacity, requests per turn, and request time budget |
| `--pending-limit COUNT` | Concurrent pending operations; default 128 |
| `--document-policy JSON` | Command capture ceilings and separate screen permission |
| `--workflow-policy JSON` | Workflow validation ceilings and maximum request timeout |
| `serve --service-policy JSON` | Persistent client admission, queues, and transport deadlines |

Omitted fields keep their current defaults.
For Rust hosts, use the independent types in `launch`, `document`, `workflow`, and `policy`.
`OperationPolicies` combines these families without granting control permissions.
Use `TerminalOperations::with_policies` with an existing scheduler.
Use `Client::with_policies` with `OwnerConfig` for a standalone owner.

For example:

```sh
target/graphics/release/terminal-engine-operations \
  --allow spawn --allow send \
  --pending-limit 16 \
  --owner-policy '{"mailbox_capacity":64,"requests_per_turn":8,"request_time":{"secs":0,"nanos":2000000}}' \
  --launch-policy '{"terminal":{"semantic_capture":"disabled","reply_policy":"host_managed","title_report_enabled":false},"intelligence_retention":{"command_capacity":32,"prompt_capacity":32,"signal_capacity":32,"timeline_capacity":128}}' \
  batch
```

Call `effective_config` with `{}` to read host policies.
To include applied session policies, use `{"session":"latest"}` on CLI or `{"id":"latest"}` on MCP.
The session report reads actual terminal settings, applied intelligence retention, and document capture settings.
An embedded scheduler has no operations-owned owner policy, so its `owner` field is `null`.
A persistent report also includes `persistent_service`.
The persistent host's ready message includes its service configuration.
Reports do not grant permission or establish that child text is trusted.

Launch capture defaults to `metadata`; reply ownership defaults to `native`.
Full semantic capture requires `"full_capture_consent":true` in the launch policy.
Changing a retention limit does not provide capture consent.
Intelligence retention defaults to 256 commands, prompts, and signals, with timeline retention disabled.
Zero disables the selected retained history.
Active commands can retain lifecycle evidence above the command capacity until they close.

With `host_managed` replies, call `submit_reply` with `{"bytes":[27,91,48,110]}`.
The host must grant `send`; other reply policies reject this operation.
On persistent sockets, the caller must also hold the input lease.
Submission does not prove child consumption.
A failed transport write can deliver a prefix; never retry reply bytes automatically.

Workflow policies keep the existing validation limits and 24-hour timeout ceiling by default.
Trusted hosts can raise them without changing client schemas.
Graph validation, input admission, deadlines, and pending admission still apply.

Document policies default to 1,024 commands, 8 MiB total output, and 64 KiB per command.
Larger capture budgets do not increase page or transport frame limits.
An oversized history entry can return `response_too_large`.
Use `document_page` with `"output":false` to get command references without their output.
Then use `document_output` with a reference, byte `offset`, and `max_bytes` to read bounded output chunks.
Use each returned `next_offset`; do not split UTF-8 characters.
An evicted reference returns `missing_command`, not empty output.
Screens remain disabled by default.
Screen capture requires host `"allow_screens":true`, request `"capture_screens":true`, and separate `"screen_capture_consent":true`.
Command capture still requires `capture_consent`.
History, pages, and exports do not disclose screen contents.
Stop or clear capture explicitly when it is no longer needed.

For 64-bit revisions, use a lossless JSON codec.
Generated TypeScript clients provide `terminalCall` or `terminalMcpCall` with contract pins.
Generate them with `typescript --surface cli`, `socket`, or `mcp`.

## Run a separate remote host and client

This example uses a real authenticated QUIC connection and a real PTY.
It has no public lookup, relay, pairing service, or file root.
It pins one client identity and grants write access without history or file access.
The fixed child accepts `ready` and prints `REMOTE:ready`; it does not offer a shell prompt.
The host lives for 1–300 seconds, or until Ctrl-C.

In the first terminal, generate dedicated keys and start the host:

```sh
EXAMPLE="$PWD/target/graphics/release/examples/local_pair"
WORK=$(mktemp -d)
HOST_ID=$("$EXAMPLE" key "$WORK/host.key")
CLIENT_ID=$("$EXAMPLE" key "$WORK/client.key")
printf 'WORK=%s\nHOST_ID=%s\n' "$WORK" "$HOST_ID"
"$EXAMPLE" --authorized-local host "$WORK/host.key" "$CLIENT_ID" 60 \
  | tee "$WORK/target.json"
```

The key command creates mode `0600` files without replacing existing files.
Share only public IDs outside this local proof. Never share private key files.
The host prints its target JSON when ready.
Its normal engine sockets can listen on other interfaces, but every connection still needs the pinned client identity.
The published target contains only loopback routes.

In the second terminal, set `WORK` and `HOST_ID` to the printed values.
Then run:

```sh
EXAMPLE="$PWD/target/graphics/release/examples/local_pair"
"$EXAMPLE" --authorized-local client "$WORK/client.key" "$HOST_ID" "$WORK/target.json"
```

The client rejects another host identity, non-loopback routes, and relay routes.
It lists the disposable session, attaches, claims input, sends once, and waits for output and final drainage.
`PASS remote PTY` requires the exact output line and exit code zero.
Input admission does not prove child consumption. Never retry uncertain input automatically.
The host stops at its deadline even if the client disconnects.
After the host stops, remove the dedicated keys and target file when no longer needed.

This is local coverage, not physical WAN coverage.
For approved two-machine checks, use the existing `wan_pair` example with the `device` feature.
Its source contains key exchange, route, relay, consent, and topology requirements.
The `reliability_tailnet` example requires the `tailnet` feature and an existing trusted LocalAPI.
Neither example grants permission to change network policy.

## Persistent local sessions

Use a private directory owned by your user, with mode `0700`.
The host can create its final directory.
Start the host in one terminal:

```sh
target/graphics/release/terminal-engine-operations \
  --allow spawn --allow send --allow resize --allow terminate \
  serve --socket "$HOME/.terminal-engine/host.sock"
```

Connect each client with:

```sh
target/graphics/release/terminal-engine-operations \
  connect --socket "$HOME/.terminal-engine/host.sock" repl
```

Enter `spawn --executable /bin/sh`, then `claim` in the first client.
In another client, use `list`, `attach --session UUID`, and `observe`.
Replace `UUID` with the session ID.
Only the input owner can send, resize, or terminate.
To transfer input, enter `release` in the first client, then `claim` in the second.
Detaching, switching sessions, or disconnecting releases ownership.
Clients share the host grants and can read terminal contents.
A lease prevents competing input; it does not isolate clients.
Stopping the host closes sessions. Restarting it does not restore running processes.

Use `connect --socket PATH --attach UUID sync` for a full observation.
Pass its cursor as JSON with `sync --cursor JSON` for later changes.
Apply updates in order: delete `delta.remove` fields, then replace `delta.set` fields.
A full response replaces all state. Keep the old cursor on error.
After reconnecting, claim input explicitly before changing the session.

The socket limits requests and responses to 1 MiB.
If a delta does not fit, `sync` returns full state.
If full state also exceeds the limit, it returns `response_too_large` without a cursor.
Oversized responses do not undo completed operations. Never retry uncertain input.
By default, the host admits 64 clients and queues 16 requests per client, within a shared 8 MiB budget.
Idle clients have no deadline. A started request has 60 seconds to complete its line by default.
The default response write deadline is five seconds.
Set these values through `serve --service-policy JSON` or `PersistentServiceConfig`.
For example, use `--service-policy '{"max_clients":128,"max_queued_bytes":16777216,"max_queued_requests_per_client":32,"request_timeout_ms":120000,"reply_timeout_ms":10000}'`.
Client counts, queue budgets, and transport deadlines must remain positive.
Overload or timeout closes the connection, not the session.

Document operations require the separate `--allow document` grant.
Starting capture also needs `capture_consent: true` and explicit command and byte limits.
On a persistent socket, claim input before changing capture.
Disconnecting does not stop capture. Stop or clear it explicitly.
History and search do not appear in automatic updates.

See [automation](automation.md) for waits, input receipts, capture evidence, and scheduler integration.
