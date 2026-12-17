# Structured documents

Enable `document` for bounded command history, queries, navigation, comparison, subscriptions, and export.
Enable `history-store` for durable, cross-session history queries.
Capture remains opt-in through `Session::start_document` or `Session::start_archived_document`.

## Queries and navigation

`Query` combines its filters with AND.
It supports literal output text, exit status, completion boundary, availability, and exclusive reference bounds.
Literal matching is case-sensitive and uses UTF-8 text, not patterns.
An empty literal matches nothing.
Unknown exit status is not a successful or failed command.
Unavailable output is not empty output.

```rust
use terminal_engine::document::{ExitFilter, Order, Query};

let query = Query {
    literal: Some("error".into()),
    exit: ExitFilter::Failure,
    order: Order::NewestFirst,
    ..Query::default()
};
```

`Document::query` returns borrowed commands lazily.
It does not copy output or snapshots.
`Document::page` returns at most 256 borrowed commands.
Pass `None` for the first cursor and use `Page::next` for later pages.
Cursors support Serde round trips and bind the document, query, and initial sequence high-water mark.
Later appends cannot move the page boundary or appear in subsequent pages.
Retention can still remove commands between requests; inspect `Page::gaps`.
A cursor from another document or query returns an error.

`Document::navigate` selects the previous, next, first, or last matching command.
Navigation uses sequence order, not query presentation order.
An evicted reference can still locate its retained neighbors.
A foreign document reference never selects a command.

## Incremental subscriptions

Create a subscription with `Document::subscribe(query)`.
Call `Document::changes` to consume its current view.
The first call reports all currently matching references as added.
Later calls report added, removed, and screen-updated references, capture state, and retention gaps.
The subscription stores references and screen availability, never output or snapshots.

`Subscription::wait_for_change` uses a condition variable, without polling or a background thread.
It returns immediately for the initial view or an unconsumed change.
Use its optional duration as a deadline.
Run blocking waits on a consumer thread, not the thread that feeds the session.
After notification, inspect the document on its owner thread.
The revision check prevents a change between inspection and waiting from being lost.
Dropping the document wakes waiters; `Subscription::is_closed` reports closure.

Changes are coalesced view differences, not an audit event stream.
A command added and evicted before consumption appears only in the retention gap counters.
A call with no new revision does not repeat the query.
Each subscription's retained state is bounded by the document's command limit.
Documents without subscriptions allocate no notification state.

## Cross-session search

`search_history` lazily searches borrowed `(SessionId, &Document)` sources.
The caller chooses and authorizes those sources.
Results retain their source ID and original command reference.
Source iteration order comes from the caller; query order applies within each source.

For durable history, call `Archive::query` with an `ArchiveQuery`.
Its optional source filter selects session IDs; an empty filter selects all sources in that archive.
Query order uses archive insertion order across sessions, not wall-clock timestamps.
The source filter accepts at most 256 session IDs.
Both result and scan limits must be between 1 and 256.
A scan decodes at most 8 MiB of stored records.
An empty result page can have a continuation cursor when the scan budget ends before a match.
Continue until `ArchivePage::next` is `None`.
`oldest_available` identifies the earliest retained archive cursor.

Archive cursors bind their query, archive handle, and initial committed high-water mark.
They survive Serde round trips while that archive handle remains open.
They do not survive reopening the database.
Flush admitted capture before querying when the caller requires those commands to be committed.
Archive queries perform database IO and belong outside the terminal parsing thread.
A remote grant does not authorize access to a host's local archive.

## Historical comparison

`Command::compare` compares two immutable commands, including commands from different sessions.
It reports exit status, boundary, and protocol changes.
For output, it reports equality, explicit unavailability, or a minimal single replacement range in each text.
Replacement ranges use UTF-8 byte offsets and never split a code point.
They exclude shared prefixes and suffixes without allocating a diff copy.
This is a contiguous replacement, not a multi-hunk line diff.
`Document::compare` resolves two references in one document and returns `None` if either is absent.
Comparison does not restore native snapshots or run a process.

## Privacy and export

`Document::export_json` exports a filtered document with an explicit `ExportPrivacy` policy and encoded byte limit.
The default policy exports metadata only.
Set `output` to disclose retained output and `screens` to disclose native snapshots independently.
Redacted payloads use `Unavailable::Privacy`; references and metadata remain intact.
Existing unavailable reasons remain intact.
The byte limit includes JSON escaping and snapshot serialization.
An oversized export fails without returning partial data.
There is no document import API for untrusted native snapshots.

Query filtering happens before redaction.
A text filter or result count can disclose information even when output is redacted.
Hosts must authorize queries and reference access before exposing them to another trust domain.
`ExportPrivacy` is a host disclosure policy, not a permission grant.
Snapshots can contain the whole screen and retained scrollback, including text outside the selected command.

The existing `Document::to_json` remains an explicit full-content export, including retained snapshots.
Use `export_json` when output crosses a privacy boundary or needs a size limit.
Pausing capture affects future capture, not retained data.
Clear the document to remove retained content.
Clearing the live document does not erase durable archive data.
Memory erasure is not guaranteed.
