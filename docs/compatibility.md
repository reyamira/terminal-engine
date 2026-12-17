# Compatibility and stability policy

This policy separates Rust API compatibility, wire compatibility, native state, generated bindings, and permissions.
A matching version does not grant terminal access or prove command success.

## Releases and source checkouts

The project is pre-1.0. Incompatible public API changes require a minor version bump.
Patch releases preserve the public API contract.
Additive features must preserve existing behavior and feature-only builds.
Release checks compare the candidate with a published baseline and review public API changes.
See [release preparation](distribution.md#verification-and-release) for the commands and limits.

Keep all engine packages on the same version, including exact native dependency pins.
Cargo permits only one `links = "ghostty-vt"` source in a dependency graph.
Do not mix a registry release with an incompatible path dependency or upstream native package.

The guides on `main` describe the current checkout and can include unreleased additions.
Use the matching release source for registry consumers.
Use path dependencies when you need unreleased features.

## Rust contracts and errors

Use documented public APIs and feature gates, not internal module locations.
Match core errors by `ErrorKind` and handle unknown categories.
Display text serves human diagnostics and can change without becoming a machine-readable contract.
Automation, persistence, remote clients, and bindings have separate error types.
See [diagnostics and errors](diagnostics.md).

Cargo unifies features across dependents.
Select features at the application boundary and verify the combinations your application uses.
A dependency can enable `shared-io` even if another dependency disables default features.

## Remote and local protocols

| Boundary | Compatibility rule |
| --- | --- |
| Native remote transport | New peers negotiate a common protocol version and capabilities. This checkout supports protocol 2. |
| Legacy remote transport | `terminal-engine/remote/2` peers retain a limited feature set without optional negotiation. |
| Older endpoints | Compatibility does not extend to 0.1.3 endpoints. Upgrade both ends before attachment. |
| Device local broker | Service and applications must agree on `terminal-engine/control/2`. |
| Operations contracts | Pin a trusted projected contract identity for the selected CLI, socket, or MCP surface. |

Wire versions are independent of crate release numbers.
Use `Client::negotiated_protocol()` or `preflight()` to check optional implementation support before requesting an operation.
Legacy peers do not advertise optional blob streams.
Build both ends from the same checkout when native synchronization is required.
A protocol match does not make arbitrary native checkpoints portable.

For operations, obtain the expected contract identity from a trusted build, not the server being checked.
Schema visibility, contract compatibility, and address discovery do not grant permission.
A reconnect can restore attachment but never restores a writer grant automatically.
For uncertain input, retain the UUID and query its receipt.

## Checkpoints, recordings, and retained evidence

Restore only trusted checkpoints from compatible native builds.
Checksums detect corruption; they do not authenticate the writer.
Native snapshots preserve terminal state, not a running process, writer authority, or verified process identity.
New readers accept version 1 parser continuations. This does not establish compatibility for unrelated native state.
Use asciicast for portable recording exchange, subject to its documented loss of native state and unfinished sequences.

Frame, event, signal, semantic-timeline, and directory cursors have separate meanings.
Do not substitute one cursor for another.
After a retention gap, obtain a fresh baseline rather than inferring missing evidence.
See [recording and recovery](recording-recovery.md) and [terminal intelligence](intelligence.md).

## Generated bindings and Python wheels

Generate the language module and native library from the same source revision and selected features.
Keep those files together when installing or distributing them.
A locally built wheel's platform tag describes the build host. It does not certify binary portability.
Review system libraries, fonts, native notices, and redistribution terms before sharing a binary.
See [Python](python.md) and [distribution](distribution.md#python-wheels).

## Platform and hardware evidence

Native sessions target Linux and macOS.
Pure Rust intelligence needs neither Ghostty nor a PTY.
CPU screenshots need no display or WGPU device.
Portable GPU rendering uses a caller-supplied WGPU device.
Native EGL output and Vulkan DMA-BUF transport have narrower Linux requirements.
See [build requirements](development.md) and [rendering](rendering.md).

A successful compile or link check is not physical GPU proof.
A loopback network check is not WAN or NAT traversal proof.
Process-group shutdown does not stop descendants that detach into other sessions.
A live process needs a live owner. Recovery files cannot replace the [supervisor](supervisor.md).

## Upgrade notes

In `0.2.0`, external discovery, relay hosting, and tailnet authorization moved behind `discovery`, `relay-server`, and `tailnet`.
Configured relay connections and private remembered routes do not need these features.

When moving from `0.2.1`, import `TargetClient` and `LeaseState` from `terminal_engine_remote::target`, not `device::target`.
Device constructors still require `device`.
`TargetClient::host()` returns `None` for a local host.
`delivery-store` enables the optional journal independently of `history-store`.
Select `device` to build `terminal-engine-supervisor`.
`device::lock` returns a `StateLock` guard. Hold it for the entire operation.
Dropping it releases the lock immediately, including during a fork.

Return to the [capability index](../README.md).
