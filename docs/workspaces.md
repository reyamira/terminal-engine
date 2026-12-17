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

## Resource limits

Catalog limits bound workspace count, total membership, per-workspace membership, metadata bytes, and serialized file bytes.
Archived groups count toward those limits.
Batch limits bound retained attachment count, concurrent operations, and each member's deadline.
The deadline includes route resolution and attachment or recovery.
The same bounds apply to authenticated discovery.
Cancellation stops pending work without repeating input or discarding retained clients.
Existing protocol limits still bound individual state transfers.
No background worker, retry timer, PTY lifetime extension, or external publication is created by the catalog.
