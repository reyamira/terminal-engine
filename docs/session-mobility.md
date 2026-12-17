# Session mobility

`terminal_engine_remote::mobility` keeps session selection separate from routing, credentials, and writer authority.

## References and restart

`SessionRef { owner, session }` identifies one session on one authenticated host. It contains no network addresses or secrets. Obtain the owner key from pairing, not terminal output.

Save a `SessionRecord` to retain the selection across application restarts. Supply current credentials and a current `Target` when you call `reference.attach(target)`. Attachment always starts read-only. It never creates a replacement session or selects another session when the original is unavailable.

`reference.rediscover(&target)` checks the host's current authorized session list. A missing session returns `false`. Authorization and transport failures remain errors. Discovery does not expand grants.

Remote and device targets must match the reference's owner key. Local targets have no network identity. The application must map the reference's owner key to the correct trusted `Host`.

Changing routes must preserve the authenticated owner key. Supervisor service, local publication, and device publication can use different keys. Those endpoints need separate references or an application-verified identity mapping. Mobility never treats different keys as aliases.

## Offline inspection

`SessionRecord::capture(reference, &target)` captures the currently authorized replica. It makes no additional host request. The offline view includes viewport text, terminal intelligence, geometry, host cursor, and lifecycle evidence.

An offline view is historical evidence. It is not a live terminal, a credential, a writer lease, or a process checkpoint. It cannot resume a process or replay input. Terminal text and child-reported intelligence remain untrusted.

`save(path)` atomically replaces a private file and synchronizes its data and parent directory. The existing parent directory must have mode 0700. The record has mode 0600. `load(path)` rejects symbolic links, hard links, nonregular files, public permissions, oversized data, and mismatched session cursors.

Records have an 8 MiB serialized limit. Storage methods block; call them outside a latency-sensitive async task. Use application-controlled paths. Storage does not encrypt terminal contents. The application owns retention, encryption, and deletion after grant revocation.

## Automatic synchronization and recovery

`Synchronizer::new(target)` returns a driver and a cloneable `RecoverySignal`. Run `driver.run(&cancel, changed)` in the application's task runtime. The callback receives each applied update and synchronization state. It can capture or publish the current replica without another network request.

The driver uses the existing host journal and full-checkpoint fallback. Idle synchronization waits for host events. It does not poll. Recovery notifications coalesce in constant memory.

Send `RecoveryEvent::Wake` after platform resume. Send `RecoveryEvent::NetworkChanged` after a network event. `RecoveryEvent::Retry` explicitly replaces a direct connection. Each event invokes bounded recovery and refreshes the replica. Keep a recovery signal while the driver runs.

The direct transport automatically retries safe reads with bounded reconnect attempts. If transport recovery fails, the driver reports `Offline` and waits for a platform event or explicit retry. Permission and protocol errors stop the driver. Completed sessions stop after final output drains.

For device targets, interrupted reads also report `Offline`. Writes with uncertain outcomes never restart automatically. After a local daemon restart, obtain its new public address through trusted local IPC. Call `DeviceClient::replace_local_addr(address)`, then notify `RecoveryEvent::Retry`. Existing calls keep their original endpoint. This does not change the session owner's identity or restore writer authority.

Cancellation interrupts idle waits and recovery. The driver retains its cached replica. Cancellation does not claim or release a writer. Use `target_mut()` between runs for explicit actions, then resume synchronization. Drop performs no asynchronous release; close the target when finished.

## Writer handoff

Call `successor.collaboration()` to get the successor's participant UUID. The current writer calls `writer.handoff(participant)`.

The host transfers authority atomically to an attached, authorized participant. The sender becomes locally unclaimed after acknowledgement. The successor calls `claim()` explicitly to acknowledge its new authority before submitting input through its target handle.

A refused or uncertain handoff never triggers rollback or automatic reclaim. Inspect host collaboration state and make a new explicit decision. Reconnection never claims a writer or repeats uncertain input. Keep each uncertain input UUID and query its receipt.
