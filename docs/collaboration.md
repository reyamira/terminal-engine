# Remote collaboration

Each remote attachment has an ephemeral participant UUID and an authenticated peer identity.
Display names are untrusted labels, not proof of identity.
A reconnect creates a new participant and never restores control, cursors, or selections.

Use `Client::collaboration()` to inspect presence, the writer, pending control requests, and annotations.
Use `Client::collaborate(Command)` to change collaboration metadata.
`watch_collaboration(Some(snapshot.cursor))` waits on an independent stream until the room changes.
Cancel a pending watch without releasing the writer lease.
`DeviceClient` provides the same methods with explicit host and session identifiers.

`Request::Claim` claims an unowned terminal for a write-granted participant.
It never displaces another writer.
A participant can send `Command::RequestControl` when its existing grant permits writing.
The current writer approves or rejects the resulting request with `Command::DecideControl`.
Approval transfers the actual terminal writer lease in one host-owner turn.
`Command::Handoff` transfers it directly to an attached, write-granted participant.
The previous writer cannot send input or resize after transfer.
Neither operation enlarges history, file, session, or expiry permissions.
Read-only observers cannot request or receive terminal control.

`Request::Release` relinquishes control.
`Host::revoke_control` revokes the current lease without removing observers.
A revoked lease cannot be reused; a still-write-granted peer can make a new explicit claim.
To remove that permission, revoke or replace its server/device grant.
Grant changes terminate existing connections and cancel their pending watches.
Disconnect removes presence, pending requests, and that participant's annotations.

Cursors and selections use zero-based visible-grid coordinates.
The host checks coordinates against its current terminal dimensions.
These are collaboration overlays, not terminal selection state or scrollback offsets.
Annotations cannot modify terminal contents.
Only an annotation's author can replace or remove it.
A resize can make existing coordinates stale; consumers must clip overlays to the current grid.

Notifications can be public or addressed to one participant.
Only the sender and recipient receive addressed notification text.
Initial snapshots omit past notifications.
Room events have a separate revision counter and retain at most 128 entries.
The cursor also identifies the room incarnation.
Unsharing and re-sharing a session invalidates old collaboration cursors.
A resumed snapshot reports `gap` when requested events have expired.
Its presence, writer, requests, and annotations always represent current state.
A gap cannot prove delivery of a notification or a missing control transition.

A room permits 128 participants and 64 annotations, with eight annotations per author.
Each participant can have one pending control request.
Names are limited to 128 UTF-8 bytes.
Annotation and notification text are limited to 1024 UTF-8 bytes.
Control characters are rejected.
The device broker keeps separate app attachments so one app cannot impersonate another participant.
The authenticated remote peer for these attachments remains the device identity.
Local app grants remain enforced by the device broker.
The broker keeps at most 16 connections per host.
An app that uses collaboration keeps its connection until revocation, host removal, or broker shutdown.
This prevents idle eviction from removing presence or silently losing a handed-off lease.

The negotiated `collaboration` capability identifies support.
Legacy peers do not advertise it; unavailable commands fail before sending.
Collaboration metadata is ephemeral and is not a terminal recording, durable message queue, or shared document editor.

## Coordinate several sessions

`collaboration::Coordinator` owns independently attached `TargetClient` handles.
Rooms use `SessionRef` keys, including the authenticated host identity and session ID.
Participant UUIDs remain separate from transport identities and display names.
Two sessions on one host remain separate rooms, even when they use the same peer key.

```rust,no_run
use terminal_engine_remote::{
    Result,
    collaboration::Coordinator,
    mobility::SessionRef,
    target::TargetClient,
};
use tokio_util::sync::CancellationToken;

async fn presence(
    first: (SessionRef, TargetClient),
    second: (SessionRef, TargetClient),
    cancel: &CancellationToken,
) -> Result<()> {
    let mut rooms = Coordinator::new(2)?;
    for (reference, client) in [first, second] {
        if let Err(rejected) = rooms.insert(reference, client) {
            let mut client = rejected.client;
            client.close().await?;
            for (_, result) in rooms.close().await {
                result?;
            }
            return Err(rejected.error);
        }
    }
    while let Some((reference, result)) = rooms.watch(cancel).await {
        match result {
            Ok(snapshot) => {
                println!("{reference:?}: writer {:?}", snapshot.writer);
                // Render current participants, requests and annotations here.
                // Handle snapshot.events once; snapshot.gap means events were lost.
            }
            Err(error) => {
                eprintln!("{reference:?}: {error}");
                break; // Let an explicit application recovery event select the next action.
            }
        }
    }
    for (_, result) in rooms.close().await {
        result?;
    }
    Ok(())
}
```

Supply attached targets through existing local, direct QUIC, or device APIs.
Insertion does not claim control, advertise a name, or discover more sessions.
Rejected insertion returns the target so the application can close or reuse it.
For local targets, the application supplies the trusted owner-key mapping.

The capacity limits both room count and concurrent watches, with a hard ceiling of 32.
Each `watch` waits concurrently on all selected rooms and returns one room update.
It cancels the other subscriptions before returning.
Successive calls rotate room priority so a busy room cannot starve another ready room.
An idle coordinator uses no polling timer, task, or recurring network request.
Cancellation returns `None` and never releases a host writer lease.
An empty coordinator also returns `None`.

Use `get(reference).snapshot()` to inspect cached presence.
A failed operation hides that room's cached presence.
Other rooms remain available.
`refresh(reference)` reads current state without consuming events that the next watch must deliver.
Command responses also preserve the event cursor.
Older snapshots cannot replace newer cached state.

When a room incarnation expires, a watch reads current authorized state once.
A changed participant UUID or room incarnation clears old events and reports `gap`.
Reconnect never restores a name, overlay, notification, control request, or writer lease.
The application must make each new change explicitly.
No metadata command is retried automatically.

Use `client_mut(reference)` for explicit terminal operations or platform-triggered recovery.
This invalidates cached presence until another update or refresh succeeds.
Local watch cancellation preserves local writer evidence.
Network watch cancellation can leave conservative, uncertain evidence because the transport might have reconnected.
An explicit `claim()` can acknowledge an existing lease; it cannot displace another writer.

Use `command(reference, Command::RequestControl)` to request control.
The current writer can approve with `Command::DecideControl { request, approve: true }`.
It can also transfer control with `Command::Handoff { participant }`.
The latter uses `TargetClient::handoff` and requires an acknowledged writer claim.
Every operation uses the existing host grant, attachment, expiry, and lease checks.
A participant UUID from another room cannot receive control.
The receiving target must call `claim()` explicitly before sending input.
Presence snapshots alone never authorize input.

Call `close().await` before dropping the coordinator.
It attempts every target close and returns each result.
After a failed close, retain the coordinator and call `close()` again explicitly.
`remove(reference)` returns the target without releasing its lease.

## Gossip assessment

[Iroh Gossip](https://docs.rs/iroh-gossip/latest/iroh_gossip/) broadcasts messages within a peer topic.
Its topic membership and broadcast events could support advisory, non-authoritative presence hints across many peers.
This room API instead needs authenticated attachment membership, recipient-scoped notifications, bounded replay, and one host-owned writer lease.
Gossip does not replace these authorization and lease rules.
It would require a separate protocol, topic admission rules, and reconciliation with host snapshots.

This implementation therefore uses the existing authenticated room subscriptions.
It adds no Gossip dependency, wire command, public discovery, or network service.
Evaluate Gossip again only when measured fan-out costs justify another presence transport.
