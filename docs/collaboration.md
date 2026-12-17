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
