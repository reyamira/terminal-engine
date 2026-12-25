# Compatibility and stability policy

This policy separates Rust API compatibility, wire compatibility, native state, generated bindings, and permissions.
A matching version does not grant terminal access or prove command success.

## Releases and source checkouts

Incompatible public API changes require a new major version.
Minor and patch releases preserve the public API contract.
Additive features must preserve existing behavior and feature-only builds.
Release checks compare the candidate with a published baseline and review public API changes.
See [release preparation](distribution.md#verification-and-release) for the commands and limits.

Keep all engine packages on the same version, including exact native dependency pins.
Cargo permits only one `links = "ghostty-vt"` source in a dependency graph.
Do not mix a registry release with an incompatible path dependency or upstream native package.

The guides on `main` describe the current checkout and can include unreleased additions.
Use the matching release source for registry consumers.
Use path dependencies when you need unreleased features.
Public registry examples and README release links use a published stable version.
Preparing an unreleased checkout does not advance those examples or links.

## Version 2.0.0

The [Node.js migration](#changes-after-170-in-200) requires application changes.
The historical 1.x contract below does not promise source compatibility across the major boundary.
The stable native C ABI remains family 1, with the existing supported target and forward contract.
Package version 2.0.0 does not authorize an incompatible C ABI change.

## Contract for 1.x

Version 1.0.0 is the stable baseline. Release candidates are for testing.

| Surface | Compatibility within 1.x |
| --- | --- |
| Public Rust APIs in published crates | Preserve documented import paths, feature names, defaults, ownership, cancellation and error semantics. Hidden internals, examples and build scripts are not integration APIs. |
| External Rust types | A breaking change to a public parameter, return type, trait bound or re-export is a breaking engine change. Keep the old interface or defer the change to the next major version. |
| CLI, MCP and Opcon | Preserve documented commands, flags, tool identifiers, required arguments and machine-readable results. Help, diagnostics and human-readable formatting may change. |
| Remote sessions | Support the 1.0 negotiated protocol and common capabilities between any two 1.x peers. A capability requires both peers and permission. Reject incompatible versions before session mutation. |
| Service IPC | Upgrade the local broker and its applications together. This is not the remote compatibility window. |
| Recordings and journals | A newer 1.x reader must read supported 1.x output or provide a documented lossless migration. Older readers need not understand newer formats. Native payload restrictions still apply. |
| Persistent stores | Back up before upgrading. New readers must open supported 1.x stores or provide an explicit migration. Never initialize an empty replacement on validation failure. Downgrade by restoring the backup with the old binary. |
| Native state | Checkpoints, parser internals, private FFI layouts and GPU handles require compatible builds. The public C ABI has a separate forward contract below. |

Patch releases fix defects without changing required inputs. Minor releases may add opt-in features and new operations.
Deprecate a stable API with its replacement and migration instructions. Keep it available until the next major release.
Do not extend exhaustive Rust enums or add required public struct fields in a compatible release.
Reject unsafe or invalid inputs even if an earlier version accepted them. Document such corrections and recovery steps in the upgrade notes.

The current Rust floor is 1.96. Raise it only in a minor or major release, with advance notice and an updated `rust-version`.
Check the supported feature combinations on the declared toolchain. A newer transitive dependency can require a different lockfile.

Operation pins identify an exact projection, not a range of compatible versions.
An additive operation can change the fingerprint. Compare the new manifest with the trusted old one before regenerating or changing pins.
Never retry an unverified operation without its pin.

## Public dependency boundaries

Choose the smallest feature set at the application boundary. Additional features from another dependency can expand it.
Use the engine's re-exports when possible. Do not assume that two installed versions of a library provide interchangeable Rust types.

| Integration | Where the dependency belongs |
| --- | --- |
| Structured terminal reports | With default features disabled, the core exposes Serde traits but not Ghostty, WGPU or Iroh. |
| Sessions and native rendering | Native VT types belong to session features. Use the exact sibling crates selected by the engine. Raw native layouts are not a persistence format. |
| GPU and accessibility | `render-gpu` exposes `terminal_engine::wgpu_renderer::wgpu`. `accessibility` exposes AccessKit trees. Neither belongs in default builds. Keep platform-specific Vulkan types in the interop integration. |
| Window events | Only the optional `winit` feature exposes Winit 0.30 types. Other hosts can use `interaction` directly without a window dependency. |
| Remote access | Use the remote crate's `EndpointAddr`, `EndpointId`, `RelayUrl` and `SecretKey`. Iroh, Tokio and cancellation types belong to the remote and service interfaces, not the core. |
| Operations | Use `terminal_engine_operations::Surface` for Opcon. MCP handlers and asynchronous adapters carry additional runtime dependencies. Use the process protocol when Rust dependency versions must vary independently. |

The API gate checks the defining crates of public types against the reviewed minimal, default and all-feature boundaries in `scripts/api_surface.py`.
Review `changed_requirements` in each `.surface.json` report even when the Rust type paths did not change.
This compares direct Cargo requirements, not every resolved transitive version. Check the resolved graph before changing a public dependency.
When a new dependency crosses a boundary, first consider an existing engine type or a narrower feature.
Only extend the reviewed boundary when consumers need the foreign type. Do not add a wrapper solely to disguise a version change.

## Client support tiers

| Tier | Interfaces | Upgrade rule |
| --- | --- | --- |
| Stable from 1.0 | Published Rust APIs, documented CLI, MCP and Opcon operations | Use the 1.x contracts above. This does not stabilize generated machine code or a Rust dynamic ABI. |
| Source and generated integrations | Python and Node.js/TypeScript | Generated language APIs remain preview. Check the application before regenerating a wrapper. Node uses its matching C SDK and Node-API bridge. |
| Preview | WASM recording replay | Use the matching JavaScript glue and WASM binary. No browser PTY or remote host guarantee. |
| Stable from 1.7.0 | [Native C SDK](client-interfaces.md#native-c-sdk) | Version 1.7.0 starts the family 1 contract on Linux x86-64 with glibc. Earlier builds remain preview. |
| Generated integrations | Swift, Kotlin, Go and C# | Their generated APIs remain preview. Unchanged clients use the stable C ABI only on the supported native target. No mobile SDK promise. |

Support does not imply publication to PyPI or npm. See [client interfaces](client-interfaces.md) and [packaging](distribution.md).

### Forward native C ABI contract

Version 1.6.0 introduced preview SDK checks. It did not promise cross-release binary compatibility.
Version 1.7.0 is the first stable native SDK release and starts this contract.
Prerelease SDKs remain preview. This policy does not declare any previous archive stable.
The version boundary and supported target are recorded in `crates/c/abi-policy.json`.

The initial target is Linux x86-64, glibc, LP64, System V C calling conventions and default C packing.
Distributed libraries require glibc 2.39 or newer. Check `BUILD.json` for other system dependencies.
This contract does not cover musl, ARM, macOS, Windows or hardware behavior.
The Node package's six target identities do not expand this stable target contract.
Cross-compilation and package inspection do not establish native execution.

Within stable ABI family 1, a newer library must accept unchanged clients built against an earlier stable SDK.
This includes saved C headers and generated clients that use the earlier SDK's schema.
Preserve exported signatures, C layouts, numeric status values, ownership, callbacks, cancellation and documented error behavior.
Preserve the `libterminal_engine_interop.so.1` library identity.
The full distribution keeps `local`, `remote`, `device` and `directory` features.
New optional features do not change existing behavior.

For schema methods, preserve argument order, record field order, result types and variant tags.
Add methods and named types instead of changing positional records.
Do not remove or reuse symbols, method names, status values or variant tags.
Keep deprecated calls until a new incompatible ABI family uses a different library identity.
Older libraries need not implement new calls. Check the ABI minimum and validate the expected schema before use.
Neither an ABI match nor a method grants permission.

Generated language source APIs and package-manager versions are not the C ABI.
Regeneration can require application changes while an unchanged earlier client remains compatible.
Keep the client's expected schema when replacing its library.
Language runtimes and external system dependencies must still meet the saved client's requirements.

Before distribution, replay the first and latest stable client baselines against the candidate.
The release check must retain all seven compiled clients, old headers, schemas, source identity and checksums.
Do not regenerate or relink those clients.
The saved C declaration checker must also compile against the candidate header.
The first stable distribution requires an explicit bootstrap decision because no stable baseline exists yet.
Keep its baseline as the permanent first baseline. Each later release also retains its own baseline.
Keep trusted copies and their recorded digests outside expiring CI artifact storage.
Never substitute a newly built candidate for a missing released baseline.
Checksums detect changes; they do not establish provenance.
These checks provide release evidence, not proof of every application behavior.

## Rust contracts and errors

Use documented public APIs and feature gates, not internal module locations.
Match core errors by `ErrorKind` and handle unknown categories.
Display text serves human diagnostics and can change without becoming a machine-readable contract.
Automation, persistence, remote clients, and bindings have separate error types.
See [diagnostics and errors](diagnostics.md).

Cargo unifies features across dependents.
Select features at the application boundary and verify the combinations your application uses.
A dependency can enable `shared-io` even if another dependency disables default features.

### Evolving settings without breaking Rust callers

Start with defaults or constructors, then set the fields you need. `#[non_exhaustive]` permits future fields on
`SessionOptions`, `SchedulerConfig`, `RenderOptions`, `HostConfig` and `DriverConfig`.
It does not extend to nested types automatically.

Existing literals for `TerminalPolicy`, `ClipboardPolicy`, `ImagePolicy`, `ResourcePolicy`,
`SessionResourceLimits`, `GpuFontOptions` and `GpuAppearance` remain valid.
Adding a field, even with a default, or adding `#[non_exhaustive]` would invalidate some callers.
Keep these layouts source-compatible. Put new independent controls on an extensible owner or a separate opt-in method.
Do not add a duplicate setting for an existing control.

For an existing session, change only the required resource limits. Starting from fresh defaults can remove unrelated limits.
For image access, use `ImagePolicy::default()` and enable only the required permissions.
Rust construction rules do not relax serialized policy validation or negotiate remote capabilities.

## Remote and local protocols

| Boundary | Compatibility rule |
| --- | --- |
| Native remote transport | New peers negotiate a common protocol version and capabilities. This checkout supports protocol 2. |
| Legacy remote transport | `terminal-engine/remote/2` peers retain a limited feature set without optional negotiation. |
| Older endpoints | Compatibility does not extend to 0.1.3 endpoints. Upgrade both ends before attachment. |
| Device local broker | Prefer `terminal-engine/control/2/input/1` for structured input. Older protocols retain their existing commands and error formats. |
| Operations contracts | Pin a trusted projected contract identity for the selected CLI, socket, or MCP surface. |

Wire versions are independent of crate release numbers.
Use `Client::negotiated_protocol()` or `preflight()` to check optional implementation support before requesting an operation.
The host must advertise `typed_paste`, `typed_mouse` or `typed_focus` for the corresponding operation.
New clients refuse these operations on older routes. They never substitute raw input.
An earlier receipt establishes neither new writer authority nor permission to repeat the operation.
Legacy peers do not advertise optional blob streams.
Build both ends from the same checkout when native synchronization is required.
A protocol match does not make arbitrary native checkpoints portable.

For operations, obtain the expected contract identity from a trusted build, not the server being checked.
Schema visibility, contract compatibility, and address discovery do not grant permission.
A reconnect can restore attachment but never restores a writer grant automatically.
For uncertain input, retain the UUID and query its receipt.

When attachment acknowledgement is lost, reconnect uses the saved connection binding to retire the predecessor.
This cleanup does not depend on having received an attachment identifier.
After a read-only controlled attachment, obtain a new writer lease before sending input.
An authenticated rejection can arrive without the optional final negotiation response.

## Checkpoints, recordings, and retained evidence

Restore only trusted checkpoints from compatible native builds.
Checksums detect corruption; they do not authenticate the writer.
Native snapshots preserve terminal state, not a running process, writer authority, or verified process identity.
New readers accept version 1 parser continuations. This does not establish compatibility for unrelated native state.
Use asciicast for portable recording exchange, subject to its documented loss of native state and unfinished sequences.

`tests/fixtures/persistence/0.8.0/provenance.json` describes the frozen checkpoint, recording and journal samples.
Regenerate fixtures only from their pinned release producer, never from the candidate under test.
An unsupported or incomplete durable store must not silently reset replay protection.
If validation fails, preserve the original store and restore a known-good backup before retrying mutations.
Recording JSON and journal v1 cannot detect every edit that still forms valid data.

Frame, event, signal, semantic-timeline, and directory cursors have separate meanings.
Do not substitute one cursor for another.
After a retention gap, obtain a fresh baseline rather than inferring missing evidence.
See [recording and recovery](recording-recovery.md) and [terminal intelligence](intelligence.md).

## Generated bindings and Python wheels

Python, Swift, Kotlin, Node.js/TypeScript, Go and C# use the same C ABI in this checkout.
`@terminal-engine/node` provides the generated Node API through one Node-API 8 bridge.
It replaces the independent `@terminal-engine/native` package and the direct Rust Node addon.
This source migration does not alter historical packages or signed release payloads.
The included Node engine library does not remove system-runtime requirements.
Host-compiler Linux bridges use system `libstdc++.so.6`; check `PLATFORM.json` field `bridge.minimumGlibcxx`.
Zig-built bridges include their C++ runtime. Runtime packaging does not expand the stable native target contract.
The direct C functions retain their ABI 1.1 layouts. The `te_sdk_*` extension requires ABI 1.2 or newer within family 1.
These numbers describe the library contract, not the engine package version.
Before passing handles, compare the runtime with the minimum for the interface.
Validate the client's expected schema separately. Optional capabilities still require permission.
The [forward native contract](#forward-native-c-abi-contract) applies only from the first supported stable native distribution.
It does not turn the 1.6.0 preview or generated language APIs into stable APIs.

Generate a new language module with its native library from the same revision and selected features.
Distribute the module with that library and its expected schema.
For an unchanged stable client, a compatible newer family 1 library can replace the original library.
Run the preserved client checks before replacement.
When migrating from UniFFI, replace both the generated code and library.
Kotlin retains the `uniffi.terminal_engine_bindings` namespace.

A wheel's platform tag does not certify binary portability.
Review `BUILD.json`, system libraries, fonts, native notices and redistribution terms before sharing a binary.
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

### Changes after `1.7.0` in `2.0.0`

Version 2.0.0 consolidates the generated API and CLI in `@terminal-engine/node`.
The generated source API remains preview; the stable C ABI contract remains unchanged.
Published 1.7.0 packages retain their original APIs, names and archive contents.
Use the matching release documentation when maintaining those installed packages.

For 2.0.0, replace `@terminal-engine/native` imports with `@terminal-engine/node`.
For the former direct Rust Node addon, migrate session creation, wait operations, receipts, typed errors and explicit disposal.
No compatibility aliases retain the former camel-case API.
See the [migration table](node.md#migrate-existing-node-applications) and installed examples before upgrading an application.

Node.js 18 is the runtime floor for the unified package.
The self-contained seven-SDK tarball targets Linux x86-64 with glibc.
The same runtime supports six optional native package targets; each target still needs its own installed-consumer evidence.

### Changes after `1.6.0`

- Version 1.7.0 starts the stable native C ABI family 1 contract on Linux x86-64 with glibc.
  Earlier SDKs and prereleases remain preview. Generated language source APIs remain preview.
- The release bundle adds independently installable Swift, Kotlin, JavaScript/TypeScript, Go and C# packages beside the C SDK and Python wheel.
  Use packages from the same release and verify their signed provenance. See [native distribution](distribution.md#seven-native-sdk-packages).

### Changes after `1.3.1`

- The browser SDK adds the optional entries `/webgpu`, `/text` and `/packed`. Existing imports, JSON frames and `onFrame` mounts are unchanged.
  See [Draw with WebGPU](client-interfaces.md#draw-with-webgpu) for fonts, fallback and recovery.
- When a program changes the default colors, every native row now updates. Remove a full refresh that worked around stale colors.
- Cells erased with an explicit background now report `background_explicit`. Renderers that use this field can draw more backgrounds.

In `0.2.0`, external discovery, relay hosting, and tailnet authorization moved behind `discovery`, `relay-server`, and `tailnet`.
Configured relay connections and private remembered routes do not need these features.

When moving from `0.2.1`, import `TargetClient` and `LeaseState` from `terminal_engine_remote::target`, not `device::target`.
Device constructors still require `device`.
`TargetClient::host()` returns `None` for a local host.
`delivery-store` enables the optional journal independently of `history-store`.
Select `device` to build `terminal-engine-supervisor`.
`device::lock` returns a `StateLock` guard. Hold it for the entire operation.
Dropping it releases the lock immediately, including during a fork.

### Changes after `1.0.0-rc.2`

- Initialize session options and service settings from their defaults before
  overriding individual fields. Use `remote::Ssh::new` for OpenSSH targets.
  Complete struct literals can require changes for the new policy fields.
- Replace `SEMANTIC_TIMELINE_LIMIT` with an explicit host budget. Timeline
  requests no longer clamp to 4,096 entries. The portable import budget is
  independent of live retention.
- Regenerate language bindings with the matching native library. Upgrade
  local service clients and their owners together. Clients should use
  effective policy reports rather than assuming a particular server budget.
- Increasing retention, transaction sizes or workflow capacity does not enable
  clipboard access, screen disclosure, full semantic capture or remote control.

### Changes after `1.0.0-rc.1`

- For plain active screen text, use `session.screen_text()` or `view.screen_text()`.
  For other reads, pass `ReadScope::{Screen, Viewport, History}` and `ReadFormat::{Plain, Vt, Html}` variants instead of strings.
  The viewport follows the observer's scroll position. The active screen does not.
- Import `NativeGpuRenderer` for native EGL. The portable renderer remains `wgpu_renderer::GpuRenderer`.
- Check the remote synchronization outcome. On `SyncOutcome::Full`, recreate views from the replacement local session.
  The host identity can stay the same even though the local session changed.
  `TargetClient::observe()` now returns `TargetObservation`. Read `outcome` before using `observation`.
- Peers negotiate `remote_errors` separately from `engine_errors`. The local broker uses
  `terminal-engine/control/2/errors/3` for typed denial, busy, invalid input and persistence failures.
  Older peers can still return text. Never infer retry safety from that text or from an unknown error.
- Start evolving options with `Default`. For required inputs use constructors such as
  `WorkflowStep::new` and `RetentionLimits::new`. Include `..` when matching extensible payloads.
  Unknown workflow results do not establish success.

### Migrating from `0.9.0` to the next release

These are Rust source changes. They do not introduce a new protocol or persistence format.
They require a new major version.

Construct evolving options with `Default` and assign the fields you need.
Outside the defining crate, even a literal ending in `..Default::default()` no longer compiles for these types.

```rust
let mut options = terminal_engine::SessionOptions::default();
options.columns = 120;
options.rows = 36;
```

Use this pattern for session, scheduler, owner, execution, rendering and typography settings.
It also applies to document, recording, persistence and stream options.
When destructuring non-exhaustive structs, include `..`.

Include a fallback arm when matching extensible events, protocol actions and error categories.
This includes intelligence and recording events, automation conditions, workflow actions, interaction effects and remote recovery notifications.
Return an unsupported result for unknown actions. Never treat an unknown event as approval, command completion or proof of delivery.
Preserve unknown errors for diagnostics. Closed choices such as directions and polling outcomes still support exhaustive matches.
Rust extensibility does not let old decoders read new wire variants. Negotiate capabilities before sending them.

For release candidates, pin the exact `-rc.N` version across Rust and Node packages.
Python uses `rcN` in the wheel version and retains the original `-rc.N` identity for native checks.
Do not combine different release candidates or substitute a final build for a candidate.

### Changes after `0.8.0`

For GPU integrations, use WGPU 31 with the engine and its rendering crates.
Queue submission can succeed without a submission index. Do not interpret a missing index as failure.

The engine now uses redb 5. Existing redb 4.6 history, delivery, directory and execution databases use compatible schemas.
This does not establish compatibility for custom tables. Back up databases before changing versions.
Blob transfers use Iroh Blobs 0.105. Iroh Docs 0.101 still uses Blobs 0.103 internally.

`terminal_engine_vt_sys::sized!` requires `Default` to initialize the object before setting its size.
Keep backing bytes alive for raw VT strings. Pass `bytes.as_slice()` rather than moving a vector into the conversion.
Operations can convert typed engine, automation and workflow errors to `contract::Failure` with `From`.
Remote error conversion requires the `remote` feature. Use the code for decisions, not the message.

Include a fallback arm when matching `SignalProtocol` and `ShellIntegration`.
Use `SIGNAL_PROTOCOLS` to enumerate the current decoders. A new Rust variant still needs a compatible wire representation.

Remote `Error`, `Request` and `Response` also require fallback arms.
Peers negotiate `engine_errors` before sending typed engine failures. Earlier peers retain string failures.
Local control added `terminal-engine/control/2/errors/2` for engine errors and retains earlier formats.
Do not retry a command merely because an engine error reports I/O failure. It is not a transport disconnect.

Use `Error::kind()` for GPU recovery decisions. Device loss, recovery required, out-of-memory and timeout are distinct.
Inspect `std::error::Error::source()` for diagnostic causes when available.
Regenerate bindings with the native library to receive the new categories.
At that time, Python, Kotlin and Swift used UniFFI 0.33. Python generation required a patched generator.
For current builds, use the [shared C library](client-interfaces.md#generate-clients-from-the-same-library).
For existing `JournalOptions` literals, set `durability` to `JournalDurability::EveryFrame` to preserve per-frame synchronization.

Review `<crate>.surface.json` beside each release API diff for open and closed enums and external type references.
The report uses public rustdoc signatures and re-exports, not private implementation dependencies.
It can miss macro-generated references and indirect bounds. It does not replace semver checks.
Treat WGPU, Cosmic Text, Iroh and Opcon upgrades as API reviews when their types cross public boundaries.

### Historical migration from `0.3.0` to `0.4.0`

Published `0.3.0` contains source revision `68ba1208b694872a5d9c03d3ce81288a62328cd0`.

Existing methods and feature names remain available.
Module extractions preserve their public import paths.
New fields and exhaustive enum variants still require source changes in some consumers:

| Published API | Checkout migration |
| --- | --- |
| `TerminalIntelligence` struct literals | Add `application: None`, or use `..Default::default()` where suitable. |
| `ProgressSignal` struct literals | Add `context_id: None` for the root execution scope. |
| `AgentMetadata` struct literals | Add `status_revision: 0` when no explicit report revision is known. |
| `CommandRecord` and `SemanticCommand` struct literals | Add `parent_id: None` when no explicit parent command is known. |
| `CommandBoundary` and `document::Boundary` matches | Handle `ContextExit` as an unfinished command, not verified completion. |
| `SignalTransitionKind` matches | Handle `InteractiveApplication` as observed VT modes, not application identity. |
| `automation::SignalCondition` matches | Handle `AgentStatus`; approval and input reports never grant host permission. |
| Remote `Request` and `Response` matches | Handle the semantic snapshot and subscription variants, including explicit recovery gaps. |
| Generated language clients | Regenerate the module and native library together; do not reuse the published native ABI. |

Fields added to serialized intelligence have reader defaults.
This lets current readers accept older reports without those fields.
It does not make an older reader accept every new enum variant.
Treat JSON consumers with closed schemas or exhaustive variant handling as migration targets too.

Nested shell command history now preserves parent relationships.
An inner command's completion does not complete its parent.
Leaving a shell scope closes unfinished commands without inventing an exit code.
Progress and agent reports remain scoped to their explicit execution context.
An ancestor report restored after a nested context is not new post-input evidence.

Remote semantic operations require negotiated capabilities and history permission.
Published peers do not advertise those additions.
Keep using existing terminal observation APIs when semantic support is absent.
Wire negotiation does not remove Rust source incompatibility.
Generated `RemoteClient` and `DeviceClient` do not expose the new semantic subscription.

Python, Swift, and Kotlin retain the existing session method signatures.
Added record fields have constructor defaults and follow the old fields.
Python wait failures raise exceptions; observations have no `failure` field.
See [Python contracts](python.md) for receipts, cancellation, and generated-client migration.

The existing replay, local PTY, rendering, and remote examples retain their API paths.
The new `execute` example requires `pty,automation`.
The new `session_perf` example requires `shared-io,recording`.
When adapting examples, select their declared features rather than enabling every feature.

Return to the [capability index](../README.md).
