# Policy-controlled remote execution

`terminal_engine_remote::execution` runs host-defined operations over authenticated Iroh connections.
It does not expose terminal input as a task API.
It does not accept remote executables, shell text, environment entries, or working directories.

## Explicit opt-in

Create an `execution::Server` and bind a dedicated endpoint with `Network::bind_execution()`.
Ordinary `Network::bind()` and device endpoints do not advertise or dial the execution protocol.
The execution ALPN is `terminal-engine/execution/2`. Upgrade both execution peers together.
Version 1 cannot represent `Interrupted` after supervisor recovery. Mixed versions
reject the handshake before submission, even when persistence is disabled.
Terminal sessions use a separate protocol and are unaffected.
The endpoint retains the existing explicit-address and relay allowlist rules.
No public relay or discovery service is enabled automatically.

Register each authenticated peer key with `Service::set_grant` before accepting its requests.
Unknown peers receive no execution access.
Terminal read or writer permissions do not imply execution permissions.
The host supplies operation names in each grant.
Environment inspection and artifact access require separate grant flags.
Tasks, results, cancellation, and history remain scoped to their submitting peer.

## Host operations

An `Operation` selects an absolute executable, an absolute working directory, fixed arguments, and a timeout.
The host can include named parameters in argument templates.
Every parameter value must exactly match the host's allowlist.
Parameters become individual process arguments, not concatenated shell text.
The host must not pass untrusted values to a shell interpreter.

The child environment starts empty.
Only host-configured environment entries and `TERMINAL_ENGINE_ARTIFACT_DIR` are supplied.
Standard input is closed.
The task cannot request inherited secrets or interactive terminal access.

```rust,no_run
use terminal_engine_remote::execution::{Argument, Operation, Policy, Server};

# async fn example() -> terminal_engine_remote::Result<()> {
let mut policy = Policy::default();
let mut greeting = Operation::new("/usr/bin/printf", "/tmp");
greeting.arguments = vec![Argument::Literal("hello\n".into())];
policy.operations.insert("greeting".into(), greeting);
let server = Server::start(policy).await?;
// Register peer grants and serve an explicitly enabled execution endpoint.
server.shutdown().await;
# Ok(())
# }
```

Create `Operation` and `Command` with their constructors.
Create `Policy`, `Limits`, and `Grant` with `Default`, then change their public fields.
These extensible types do not permit external struct literals.
Execution statuses and outcomes can gain variants.
Use a fallback when matching them and `..` when matching outcome fields.

### Owner-selected resource policy

`Policy::limits` sets supervisor-wide resource admission.
The defaults remain two workers, 32 queued tasks, 64 retained results, and 32 MiB of retained payload.
Each pipe retains 256 KiB by default; artifacts share a 4 MiB task budget.
Connection and stream defaults remain 16 connections and eight streams per connection.
`Limits::principals` defaults to 256 lifetime identities.
Revocation does not release a principal's replay-protection slot.

Owners can raise worker, queue, history, principal, connection, and stream counts above the former fixed ceilings.
Owners can raise `Limits::history_page` above its default 128 entries, up to the frame-derived `MAX_HISTORY_PAGE`.
History bytes can exceed the former 256 MiB ceiling.
Limits must remain positive, except that zero artifact bytes permits only empty artifacts.
History must hold one full task payload; validation rejects accounting overflow.
`Operation::timeout` can exceed one hour when its deadline and millisecond representation remain valid.
These settings do not change operation allowlists, grants, or artifact permissions.

The execution protocol still bounds untrusted requests to 256 KiB.
Operation names, parameter shapes, and description limits keep requests and environment replies bounded.
`MAX_OUTPUT_BYTES` derives the per-pipe ceiling from the 32 MiB reply frame and worst-case JSON expansion.
`MAX_ARTIFACT_SIZE` derives the artifact ceiling from its worst-case range-manifest size.
The task artifact budget can exceed the former 8 MiB ceiling, but cannot exceed this manifest bound.
Larger artifacts remain memory-backed; set host memory and disk quotas.
Older execution clients reject artifacts above 8 MiB.
Upgrade those clients before publishing larger artifacts.

`Policy::transport` selects separate execution handshake, exchange, and long-poll deadlines.
Defaults remain ten, five, and 30 seconds.
`Client::connect_with_config` selects the client's independent `TransportConfig`.
Use compatible client and host long-poll ceilings.
The coordinator uses its client's long-poll ceiling.
Deadlines must be finite, positive, and representable.

`Service::limits()` and `Service::transport_config()` report the validated owner settings.
The grant-gated environment response includes these settings in `limits` and `transport`.
These fields are `None` for older hosts that do not report them.
Clients must not interpret missing settings as host defaults.

```rust,no_run
use terminal_engine_remote::execution::{Policy, Server};

# async fn example() -> terminal_engine_remote::Result<()> {
let mut policy = Policy::default();
policy.limits.queue = 2048;
policy.limits.history = 4096;
policy.limits.history_bytes = 512 * 1024 * 1024;
policy.transport.wait_timeout = std::time::Duration::from_secs(60);
let server = Server::start(policy).await?;
assert_eq!(server.service().limits().queue, 2048);
server.shutdown().await;
# Ok(())
# }
```

## Submission and supervision

`Command` contains an operation name, allowlisted parameters, a UUID, and a sequence number.
Use a fresh UUID and a strictly increasing sequence for each intentional invocation.
`last_sequence` returns the peer's last accepted sequence after reconnection.
Concurrent producers must coordinate sequence allocation and submission order.
A retained identical command returns its original task without running it again.
A changed command with the same UUID is denied.
An old sequence remains rejected after result eviction or grant replacement.

A network failure during submission can leave the outcome uncertain.
Query the task UUID or retained history before starting another intentional invocation.
Do not replace an uncertain command with a fresh UUID to retry it.

The supervisor owns accepted tasks independently of client connections and listener shutdown.
A disconnected client can reconnect, inspect its task, or cancel it.
`wait` uses task notifications and a bounded long-poll deadline, not periodic process checks.
Deadlines include queue time and cannot exceed the operation's host timeout.
Queued cancellation completes immediately.
Running cancellation kills the owned process group and reaps the leader.
Grant removal, grant replacement, grant expiry, and supervisor shutdown cancel unfinished tasks.

`Server::shutdown()` waits for worker cleanup.
Dropping the server requests cancellation but cannot wait for cleanup.
Keep the Tokio runtime alive until `shutdown()` completes.
`Service::serve` borrows the endpoint; the caller must close that endpoint separately.
Only one listener can serve a supervisor at a time.

## Bounded multi-host coordination

`Coordinator::new(parallel_hosts)` accepts a positive owner-selected concurrency count.
`Coordinator::with_limits(CoordinatorLimits)` also selects host and command admission.
`Coordinator::limits()` reports the effective settings.
`run` takes existing authenticated `Client` connections, one `HostPlan` per peer, one absolute Tokio deadline, and a cancellation token.
Each plan contains explicit commands with caller-assigned UUIDs and strictly increasing sequences.
Build each plan with `HostPlan::new(client, commands)`.
Groups default to at most 64 hosts and 256 commands; owners can raise these limits.
Validation rejects duplicate peers, duplicate task UUIDs within a host, and unordered sequences before submission.
Coordinate other producers and concurrent groups separately; the coordinator does not reserve remote sequences.

Hosts run independently within the concurrency bound.
Commands on each host run sequentially, including completion and result retrieval.
A host error or unsuccessful task stops that host's remaining commands, not other hosts.
Reports preserve input order and retain each command's UUID, sequence, result, or error.
`NotSubmitted` means the coordinator did not attempt submission.
`Failed` can contain an accepted task; inspect that task before taking further action.
An `Error::Uncertain` means submission can have reached the host.
No command is automatically resubmitted, reconnected, or assigned a replacement UUID.

The same deadline covers scheduling, submission, notification-based waiting, result reads, and cancellation requests.
Cancellation stops new submissions and requests cancellation of each active or possibly submitted task.
`Stopped` records the stop reason, last acknowledged task, and cancellation response.
Without an acknowledged task, submission remains uncertain.
A cancellation error does not prove the remote process stopped.
At the deadline, no time remains for a remote cancellation exchange.
Dropped coordinator futures cannot perform cleanup; accepted tasks remain host-owned.
Reconnect explicitly and inspect or cancel their original UUIDs.

## Results, artifacts, and retention

Results contain status, exit code, separate stdout and stderr captures, artifact descriptors, and collection errors.
Output capture drains both pipes concurrently but retains only the configured byte ceiling for each pipe.
`truncated` identifies byte-ceiling loss or an inherited pipe that did not close before final drain expired.
Artifact failures remain explicit even when the process exits successfully.

Each task receives a new private artifact directory through `TERMINAL_ENGINE_ARTIFACT_DIR`.
Host artifact declarations select relative paths inside that directory.
The working directory is never an artifact source.
Previous runs and concurrent tasks therefore do not share an artifact output directory.
Artifact reads reject symlinks, parent traversal, and non-regular files.
The supervisor snapshots artifacts before deleting the temporary directory.
Descriptors contain a size and BLAKE3 digest.
Reads return at most `ARTIFACT_CHUNK` bytes and require both ownership and artifact permission.

History pages contain metadata only and use the submitting peer's sequence as the page cursor.
Results and immutable artifact snapshots share count and byte retention ceilings.
Eviction removes the result and artifact bytes together.
Queues, worker counts, connections, streams, output capture, artifact capture, and registered principals have explicit bounds.
By default, history and replay protection last only for this supervisor process.

### Opt-in restart recovery

With the `delivery-store` feature on Unix, use `Server::start_durable(policy, path).await`.
The path selects a dedicated private redb file, not a delivery evidence store.
Its parent directory must exist and remain host-controlled.
The file must have no group or other permissions, symlinks, or hard links.
Only one supervisor can open it.
Release all `Service` clones after shutdown before reopening the file.

The journal commits each authenticated peer, command UUID, command contents, and sequence before execution.
It commits completed results and artifact snapshots before publishing completion.
Grants are not persisted.
After every restart, the host must issue current grants before any task, history, result, or artifact access.
Ownership, operation permissions, artifact permissions, and grant expiry still apply to every request.

A reservation without durable completion becomes terminal `Interrupted` on restart.
This includes queued tasks, running tasks, and tasks whose completion did not reach disk.
An interrupted result does not prove whether the operation caused side effects.
Its start timestamp can be absent even when the process ran.
Recovery never restarts or resubmits these commands.
An identical retained submission returns the interrupted task without execution.
Inspect the original UUID and resolve uncertain side effects outside the supervisor.

Recovered results and artifacts obey the current history count and byte ceilings.
Eviction removes their journal rows together, including when restart uses smaller limits.
Replay sequence high-water marks survive result eviction, grant replacement, and restart.
The journal uses `Limits::principals` for peer identities; revocation does not free sequence slots.
Recovery bounds task admission by `Limits::recovery_tasks()` before applying current retention.
That bound covers the configured history, queue, and workers, with the former 2,080-task bound as a compatibility minimum.
When reopening a larger journal, retain sufficient admission limits for its existing rows.
Reducing history count or bytes still evicts older results during recovery.
Each decoded task row also has a wire-derived byte bound.
Deleting or replacing the journal discards replay protection.
Do not restore an older journal or reuse it with a different host identity.

Journal writes use immediate redb durability and can block synchronous service calls.
Storage failures reject further submissions and prevent queued work from starting.
A completion write failure adds an explicit result error; that completion is not guaranteed after restart.
The default in-memory server does not create a journal.
Retention bounds live records, not filesystem allocation or secure erasure of deleted pages.
Use host disk quotas and protect backups because the journal contains commands, output, and artifacts.
Recovery does not attach to or kill processes left by an unclean supervisor exit.
Use an external service manager or sandbox for crash-time process cleanup.

### Resumable task artifact downloads

Fetch `Client::artifact_manifest(task_id, name)` and keep the returned `ArtifactManifest`.
It binds the task UUID and artifact descriptor to BLAKE3 hashes for each 64 KiB range.
`download_artifact` accepts that manifest, an exclusive read/write regular file, one absolute deadline, and a cancellation token.
It rejects append-only handles and manifests above `MAX_ARTIFACT_SIZE`.
Empty artifacts are supported.

Reconnect explicitly and call the method again with the same manifest and partial file to resume.
It verifies existing ranges and fetches only missing or corrupt ranges.
Every fetched range must match the descriptor, offset, length, and range hash.
Success verifies the complete stored content, truncates trailing bytes, and syncs the destination.
Errors and cancellation preserve the partial file; do not consume it before success.
Keep the file exclusive throughout each call.
Pending local file operations finish before return, even if the deadline expires.
The method checks the current manifest and grant even when all local bytes already match.
The host checks ownership and current artifact permission for every remote range.
Revocation or eviction can prevent resumption; a non-durable host restart also loses artifacts.
The downloader never resubmits the task to recreate an artifact.

### Iroh Blobs fit

Session exports already support optional Iroh Blobs transport.
Execution downloads reuse the existing BLAKE3 identity and destination-handle checks, with task-scoped authenticated range requests.
They do not expose the session Blobs protocol or enable a service.
Iroh Blobs could supply verified content-addressed range transport for larger task artifacts.
It cannot replace task ownership, operation grants, retention limits, or revocation checks.
The bounded range protocol needs no additional store or transport dependency.

## Host ownership and security limits

Execution runs with the host process's operating-system identity.
This module is not a sandbox, container, filesystem permission boundary, or hostile-code executor.
Only publish operations that are safe for every parameter value in their allowlists.
Use a restricted account or an external sandbox when an operation needs stronger isolation.
Captured output and artifacts can contain private information.
Grant access only to trusted peers and only for the required operations.

Working directories and installed executables remain host-owned resources.
Concurrent operations can affect the same working directory unless the host selects isolated directories.
The private artifact directory prevents accidental cross-task export; it does not restrict a trusted program's filesystem access.
A malicious program with the same OS identity can deliberately read other host files or escape its process group.
Programs must not escape their supervised process group.
Group cleanup occurs before the leader is reaped, so numeric PID reuse cannot target a later process group.
An escaped descendant cannot extend pipe capture indefinitely; final drain has a separate deadline.
OS-level CPU, memory, filesystem, and disk quotas remain the host's responsibility.

The supervised backend currently requires Unix.
Other platforms reject server construction rather than claim incomplete process-tree supervision.
