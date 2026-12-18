# Durable workspaces

`terminal_engine_remote::workspace` stores named groups without owning their PTYs.
`WorkspaceId` stays the same after a rename.
Names are unique within one catalog and use exact, case-sensitive matching.
`mobility::SessionRef` identifies each member by authenticated owner key and session ID.
A process restart creates a new session ID; a workspace does not recreate that process.

## Storage and lifecycle

Open `Store` with a private directory and explicit `Limits`.
The directory must have mode 0700; catalog files must be private regular files without hard links.
One owner holds a stable sibling lock for the lifetime of the store.
A second owner receives `Error::Busy`.
Run synchronous catalog operations on the application's storage thread.

Create, rename, membership, metadata, archive, restore, and delete operations replace the catalog atomically.
The store synchronizes the new file and its directory.
Failed validation or a failure before replacement preserves the previous catalog and revision.
If directory synchronization fails after replacement, `Error::Uncertain` reports that the change is already visible.
Inspect the current catalog before retrying that operation.
For an uncertain creation, use `named` to find the resulting workspace.

Archiving prevents new batch attachments.
It does not close existing handles or revoke a grant.
Deleting a workspace removes only its catalog data.
Neither operation stops a PTY or withdraws a publication.
`subscribe` supplies revision notifications without polling or terminal content.
Subscribe before checking the revision and catalog.

## Membership and discovery

Each `Member` contains a stable reference, a relationship, and bounded application metadata.
The relationships are `Local`, `Published`, and `Remote`.
`Published` requires a device target; `Remote` rejects local targets.
A local target relies on the trusted application's owner-key-to-Host mapping.
The same reference can belong to several workspaces, but only once within one workspace.
Metadata keys and values are data, not commands or connection routes.

Use `workspaces`, `named`, and `containing` for catalog discovery.
Use `Workspace::discover` to check current membership through approved targets.
Each result distinguishes present, absent, denied, disconnected, and deadline outcomes.
Discovery does not scan the network or attach to a terminal.
The existing device discovery and directory APIs supply approved routes separately.
Addresses, private keys, writer leases, and grants are never stored in the workspace catalog.

## Batch attachment and recovery

```rust,no_run
# async fn example(host: std::sync::Arc<terminal_engine_remote::Host>, workspace: &terminal_engine_remote::workspace::Workspace) -> terminal_engine_remote::Result<()> {
use terminal_engine_remote::{Access, target::Target, workspace::{Batch, BatchLimits}};
use tokio_util::sync::CancellationToken;

let cancel = CancellationToken::new();
let mut batch = Batch::attach(workspace, BatchLimits::default(), &cancel, |_| {
    let host = host.clone();
    async move { Ok(Target::local(host, Access::READ_ONLY)) }
}).await?;
for attachment in batch.attachments() {
    if let Some(error) = attachment.error() {
        eprintln!("attachment failed: {error}");
    }
}
batch.close().await;
# Ok(()) }
```

A resolver returns a fresh `Target` for the requested member.
For network targets, the authenticated target owner must match the stable reference.
Existing target and device APIs enforce live grants, session scope, expiry, and writer rules.
Workspace membership never grants terminal access.
Attachments start without writer claims.

A batch retains the membership snapshot used at creation.
Later catalog edits do not redirect existing clients.
Each member has an independent result, so one failure does not discard successful attachments.
Call `recover` after a platform wake, network notification, or explicit retry.
It refreshes retained clients and attempts missing attachments once.
It does not poll, restore writer claims, replay input, or create replacement sessions.
Recovery preserves existing clients and their uncertain writer evidence after failed refreshes.

Use `Attachment::client_mut` for explicit terminal operations and writer claims.
Call `close` before dropping the batch.
A failed close retains the client and error for another close attempt.
Dropping a batch does not perform network requests.

## Explicit offline replication

`Store::export_workspace(id)` exports one stable ID, not the whole catalog.
The snapshot contains its name, lifecycle, metadata, and stable member references.
The format has no fields for member relationships, structured routes, credentials, or grants.
Metadata remains application data; remove secrets before exporting it.
An absent snapshot explicitly represents deletion of that ID.
An absent unrelated workspace never changes another workspace.

Use `Snapshot::to_bytes(limits)` and `Snapshot::from_bytes(bytes, limits)` for offline exchange.
Exports and decoded snapshots use stable member ordering and sorted metadata keys.
Their encoded bytes are deterministic.
The decoder checks the byte budget before parsing and rejects unknown fields and unsupported versions.
Snapshots are untrusted application data, not signatures or permission grants.
Authenticate the source and approve the workspace before importing it.
For an opt-in authenticated network exchange, see [Remote connectivity](remote.md).

```rust,no_run
# fn example(local: &mut terminal_engine_remote::workspace::Store, remote: &terminal_engine_remote::workspace::Store, id: terminal_engine_remote::workspace::WorkspaceId, local_owner: terminal_engine_remote::EndpointId) -> terminal_engine_remote::Result<()> {
use terminal_engine_remote::workspace::{Limits, Reconcile, Snapshot};

// Both applications explicitly agree that this ID has no shared baseline yet.
let common = Snapshot::absent(id);
let bytes = remote.export_workspace(id)?.to_bytes(Limits::default())?;
let incoming = Snapshot::from_bytes(&bytes, Limits::default())?;
match local.import_workspace(&common, &incoming, local_owner)? {
    Reconcile::Applied | Reconcile::Unchanged => {
        let accepted = local.export_workspace(id)?;
        // Exchange and accept the same result before advancing either baseline.
        let _ = accepted;
    }
    Reconcile::Conflicts(fields) => eprintln!("resolve workspace conflicts: {fields:?}"),
}
# Ok(()) }
```

Retain the exact common snapshot until both applications accept the same resulting snapshot.
For later exchanges, supply that snapshot instead of `Snapshot::absent`.
The store does not infer shared history from catalog revisions, timestamps, or arrival order.
The caller must supply a real common baseline; this API cannot prove its history.
Do not replace the baseline with the latest incoming snapshot before reconciliation.

Import performs a three-way comparison between the common, current local, and incoming snapshots.
It merges independent name, lifecycle, metadata-key, membership, and member-metadata changes.
It detects divergent values and deletion-versus-edit conflicts.
Metadata keys and member references absent from an edited snapshot represent removals relative to the baseline.
Workspace deletion uses an explicit absent snapshot with the same stable ID.
A stale snapshot equal to the common baseline does not overwrite local edits or resurrect a local deletion.
Repeating an accepted import makes no new revision.

`Reconcile::Conflicts` reports affected fields and changes nothing, including independent fields.
Resolve conflicts with explicit store operations and exchange the resolution against the retained common baseline.
Before writing, import validates the complete resulting catalog against existing storage limits and name uniqueness.
A rejected import preserves unrelated workspaces, local state, and the revision.
The existing `Error::Uncertain` rule still applies after a visible replacement.
Inspect and export current state before any explicit retry.

Supply the trusted local owner key to rebase imported relationships.
Members owned by that key become `Local`; other members become `Remote`.
An existing local `Published` relationship remains published.
The import cannot create a publication or grant access.
It starts no service, listener, retry task, or polling loop.

## Continuous approved-peer synchronization

`workspace::sync::Sync` continuously exchanges one approved workspace with one explicitly selected peer.
Both applications must approve that peer and supply the same exact common snapshot.
Use `Network::bind_workspace` for its dedicated endpoint.
It advertises the separate `terminal-engine/workspace-sync/1` ALPN alongside one-shot exchange, never terminal access.
The caller admits incoming connections and selects the matching protocol.
No peer discovery, public relay, automatic reconnect, or catalog-wide replication occurs.

Create `Sync::new(peer_id, common, limits)` on each side.
Pass a shared `tokio::sync::Mutex<Store>` and a `CancellationToken` to `connect` or `accept`.
For `accept`, supply the trusted receiving endpoint's identity as `local_owner`.
The endpoint address must identify the approved peer.
Authentication and common-baseline comparison precede snapshot exchange.
Wrong identities, wrong protocols, differing baselines, oversized snapshots, and invalid workspace IDs stop synchronization.
No grants, routes, credentials, writer claims, or PTY operations cross this boundary.
Metadata remains untrusted application data and can contain secrets unless the application removes them.

Both peers can edit while synchronization runs.
Store revision notifications and incoming stream readiness drive synchronization; there is no polling timer.
Each round merges both captured snapshots against the acknowledged baseline.
Imports equal to that baseline and unrelated catalog changes do not produce echo rounds.
Edits during transfer participate in another three-way merge before writing.
Storage locks never span network waits.
Catalog operations remain synchronous; use an application storage runtime that permits these bounded disk operations.

Each handshake and active round has a 15-second deadline.
Idle synchronization waits without an application timer.
Cancellation interrupts handshake, idle waits, and active transfers, then closes only that connection.
The caller owns endpoint shutdown and cancellation while waiting for `Endpoint::accept`.
Dropping the synchronization future does not spawn detached work or close the caller's endpoint.

`Stopped::Conflicts` retains the common, local, and incoming snapshots with the conflicting fields.
That conflicting import changes no catalog field or revision.
Synchronization stops instead of overwriting a conflict.
Resolve the retained versions explicitly, then establish an agreed baseline before restarting.
Storage validation and durability errors also stop synchronization.
A failure before replacement preserves that store's previous catalog and revision.
After replacement, `Error::Uncertain` reports a visible import and its revision notification has been sent.
Neither failure confirms a new baseline on the failing peer.
The other peer can already have imported the merged snapshot, so inspect both catalogs before restarting.
An explicit retry uses the retained common snapshot, not the visible imported snapshot as a new baseline.
Unchanged imports retry pending directory synchronization before they can confirm a baseline.
Reopened stores also synchronize the directory before confirming an unchanged import.
If that synchronization fails again, the store reports `Error::Uncertain` without changing its revision.

Use `subscribe_baseline` to retain confirmed common snapshots, including explicit deletion snapshots.
Notifications coalesce; read the latest value after each notification.
`Sync::common` retains the last acknowledged snapshot after cancellation or failure.
Persist it separately from catalog revisions.
Acknowledgement does not provide a distributed transaction or crash-atomic baseline storage.
A disconnect can follow a visible import before both peers acknowledge or persist the new baseline.
Inspect both retained baselines and catalogs before resuming.
If baselines differ, synchronization fails closed; it never guesses history or silently replaces either baseline.

### Iroh Docs fit

The existing optional `iroh-docs` 0.101 dependency supports signed namespace entries and efficient replica synchronization.
Its entries identify content hashes; the content itself requires a separate transfer.
Its live protocol also uses Blobs and Gossip.
See the [Iroh Docs API](https://docs.rs/iroh-docs/0.101.0/iroh_docs/).

The device directory already uses signed Docs records for bounded, authenticated session discovery.
That format describes short-lived, single-host directory data, not shared workspace history.
Docs does not define this catalog's per-field three-way conflicts, explicit common snapshot, relationship rebasing, or atomic catalog validation.
Using its live replica protocol would add service and capability management beyond this explicit offline exchange.
This implementation therefore reuses the existing workspace store without enabling Docs, Gossip, or Blobs services.
Both workspace exchange protocols carry these snapshots without changing their reconciliation rules.

## Resource limits

Catalog limits bound workspace count, total membership, per-workspace membership, metadata bytes, and serialized file bytes.
Archived groups count toward those limits.
Batch limits bound retained attachment count, concurrent operations, and each member's deadline.
Create `Limits` and `BatchLimits` with `Default`, then change their public fields.
Their fields can grow without requiring caller changes.
The deadline includes route resolution and attachment or recovery.
The same bounds apply to authenticated discovery.
Cancellation stops pending work without repeating input or discarding retained clients.
Existing protocol limits still bound individual state transfers.
No background worker, retry timer, PTY lifetime extension, or external publication is created by the catalog.
