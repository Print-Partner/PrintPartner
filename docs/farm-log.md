# Farm log

The farm log is the Farm screen's record of farm actions across the whole
fleet, newest first, with the undo each entry allows (GRE-1126). It is part of
the replacement Rust API. Node has no such route.

| Route | Body | Generated client |
| --- | --- | --- |
| `GET /api/v2/farm-log` | `FarmLogPage` | `listFarmLog` |
| `POST /api/v2/farm-log/{id}/undo` | `FarmLogEntry` (the appended undo entry) | `undoFarmLogEntry` (`routePath` percent-encodes the string `id`) |

Both routes are also served without the `/api/v2` prefix, like the burst
routes beside them in `pp_api::checkoff::checkoff_router`. Admission is
`pp_api::accepted::Gate`: loopback Host and Origin checks, then a session
cookie or an API key. Each request runs as one writer transaction in
`pp_storage::checkoff_progress`, so a page and an undo see the same state.

The replacement UI shows the log at `/farm/log`, linked from the Farm screen
(GRE-1101). It reads the first page and loads older pages with `cursor`. An
entry whose `undo.undoable` is true gets an Undo button, which sends the
bodyless `POST /api/v2/farm-log/{id}/undo` once (clicks while it is in flight
send nothing) and reloads the log; every other entry shows its reason in words,
and a refused undo shows the core's detail. A send whose answer is lost is
resent; if the resend finds the burst already undone, the first send landed and
the screen says it was undone. If every send is lost, it says the undo may not
have reached the core and shows the reloaded log. With the Farm module off the
screen says so and never reads the log.

An undo here may be of the change that Farm and Today offer to undo with Ctrl+Z.
They compare the `undo_token` of each entry with the one they hold, and stop
offering a change that was undone here or that a read of this log says can no
longer be undone.

## Filament deductions

The screen opens with a **Filament deductions** list of Spoolman deductions
(GRE-411). It reads `GET /api/v2/spoolman/deductions` (`listSpoolmanDeductions`),
the newest 100 rows of every Build, newest first, and shows each row's time,
spool, grams, Build and state. A skipped row gives its reason. With the Spoolman
module off the list says so and never reads deductions.

An `unknown` or `failed` row also reads `GET /api/v2/spoolman/deductions/{id}`
(`readSpoolmanDeduction`) and shows the grams Spoolman reported for the spool
before the send and reports now, or "not known". It offers the answers that
`POST /api/v2/spoolman/deductions/{id}/reconcile` takes for its state:

| State | Answers |
| --- | --- |
| `unknown` | **Deducted** (record it as applied; nothing is sent), **Retry** (send once more), **Dismiss** (nothing is sent) |
| `failed` | **Retry**, **Dismiss**. The core refuses `deducted` for a failed send. |

One answer is sent at a time; clicks while it is in flight send nothing. The
core's answer replaces the row in the shared deduction cache, so the row changes
in place without reading the list again, and the Build Overview's Filament
section shows the same row. Each row links to its Build; once that Build has no
`unknown` or `failed` row left, its Overview opens without the Filament notice
(GRE-1757). A refused answer shows the core's detail and reads
the list again. An answer whose reply is lost is not resent: the screen says it
may not have reached the core and reads the list again.

The list shows whatever state the log itself is in (loading, empty, error), so a
deduction whose burst entry the log no longer keeps can still be answered. The
log follows under **Actions**. With the Farm module off the screen shows only
that the module is off.

## What is logged

| `kind` | Source | Undo |
| --- | --- | --- |
| `checkoff_burst` | An entry storage appends to the `printer.farm_log` setting in the same transaction as a new `POST /printer-checkoff/verify-batch` burst | Allowed while the burst's undo checks pass |
| `checkoff_burst_undo` | An entry appended in the same transaction as a successful burst undo, through any undo route: `POST /printer-checkoff/verify-batch/undo`, this log's, or Build history's (GRE-1259, [Build history](build-history.md)) | Never (no redo) |
| `send` | The existing items of the `printer.send_queue` setting, read as the farm reads parse them; items without `created_at` are skipped | Never: dispatch and cancel are printer commands |
| `queue_move` | An entry appended in the same transaction as a Move of one queued item, or one entry for a whole Bulk move ([Send queue](send-queue.md), GRE-2239) | Allowed while nothing changed the send queue since |
| `queue_reorder` | The same, for a Reorder | As `queue_move` |
| `queue_requeue` | The same, for a Requeue. Its undo deletes the copy, then tries once to delete its staged file | As `queue_move` |
| `queue_reflow` | The same, one entry for a whole Reflow apply; a preview writes none | As `queue_move` |
| `queue_undo` | An entry appended in the same transaction as the undo of any of these four, through `POST /printer-send-queue/undo` or this log's undo. Its summary is `Undid:` and the summary of the change, or `Undid a queue change` when the log no longer keeps that change | Never (no redo) |
| `printer_cancel` | A durable `printer-cancel` job that is `succeeded`, `reconciliation_required`, or `failed` after reconciliation ([Printer cancel](printer-cancel.md), GRE-2224). Its summary is `Cancelled …`, `Cancel of … has an unknown outcome` or `Cancel of … did not reach the print` | Never: a printer command |

The log copies nothing it can reuse. A burst entry stores its sequence
number, time, undo token, Build and printer ids, unit counts and bed count; the
burst receipt in `printer.checkoff_bursts` stays the only copy of what undo
restores. A queue entry stores its summary, naming printers as they were called
then, since the rows it names later change or go away; the queue's own undo
record stays the only copy of what undo restores. A queue call that is refused,
or changes no row, writes no entry. A send entry is the queue item itself, so a
cancelled send shows `send_state: "cancelled"` on its one entry rather than a
second record. Its `summary` follows the state, using History's wording and
naming the printer by the item's `host_name`, or by the configured printer's
name when it has none (Move clears it), then by its `printer_id`: `Queued`,
`Sending`, `Sent`, `Send of … failed`, or `Cancelled send of …`.

An idempotent replay of a burst returns its stored receipt before any write,
so it appends nothing; a resend of an undone burst's key is refused with 409
`burst_undone` and appends nothing. A refused burst or refused undo rolls its transaction
back and appends nothing. The log keeps the newest 10,000 entries
(`MAX_ENTRIES`); sequence numbers keep increasing after older entries are
dropped. The farm log adds no redo.

## Entries

Every `FarmLogEntry` has `id` (`send:{queue item id}`,
`printer_cancel:{job id}`, or `{kind}:{seq}` for every other kind), `kind`, `at`
(RFC 3339), `summary`, `build_ids`, `printer_ids`, `units_confirmed` and
`units_rejected` (bursts only), `undoes` (the entry an undo reversed, when still
kept), `send_state` (sends only), `undo_token` (queue changes only: the token the
change's own answer gave) and `undo`:

| `undo` | Meaning |
| --- | --- |
| `{"undoable": true, "reason": null, "detail": null}` | `POST /api/v2/farm-log/{id}/undo` would succeed now |
| `already_undone` | The burst or queue change was undone |
| `receipt_expired` | The burst's receipt is older than the 100 receipts storage keeps |
| `state_changed` | A link, progress row or outcome the burst wrote, or a later verify or progress change that depends on its units, changed since; `detail` is the undo route's refusal text |
| `queue_changed` | Something changed the send queue after this queue change |
| `archived` | A Build the burst touched is archived |
| `printer_command` | A send |
| `undo_entry` | An undo entry |

The undo state of a burst entry is computed for the page by the same checks
the undo runs (`burst::undo_blocked`), without writing.

## Undo

`POST /api/v2/farm-log/{id}/undo` takes no body. For a burst entry it runs the
compensating burst undo (see [Checkoff bursts](records/d19-publication-client.md#checkoff-bursts-gre-1090))
and answers the `checkoff_burst_undo` entry it appended. It answers 409 with
the reason when the burst was already undone or its touched state changed,
409 `A printer command cannot be undone` for a send, 409 `An undo cannot be
undone` for an undo entry, and 404 `Farm log entry not found` (code `farm_log_entry_not_found`)
for an id that is not in the tenant's log or send queue, whatever its prefix. A burst entry whose receipt is gone answers the burst
undo's 404 `Checkoff burst not found`.

For a queue entry it runs the send queue's undo and answers the `queue_undo`
entry. It answers 409 `already_undone`, or 409 `version_changed` when anything
changed the queue since, and then changes nothing. After an undone Requeue
commits, the route tries once to delete the copy's staged file; a file it
cannot delete, or a crash before the delete, leaves the copy on disk. No
printer, webhook or Spoolman call happens.

The burst and its undo run through `checkoff_progress`, so they write the
`checkoff.progress_changed` domain events it already writes, one per changed
Part, in the same transaction as the farm log entry (see
[Domain events](domain-events.md)). The farm log adds no event type of its
own, and not every new entry comes with an event: a burst that changes no
Part (every unit rejected or already complete), an undo that only restores
links and outcomes, and a send state change write none. A client that shows
the log reloads it after its own burst or undo and on those events, and
otherwise rereads it as it rereads the send queue.

## Paging

| Query | Meaning |
| --- | --- |
| `limit` | Entries per page, 1 to 200. Default 50. |
| `cursor` | The previous page's `next_cursor`. |

Entries sort by time, then id, both descending; within one millisecond a
logged entry's sequence number compares as a number, so `checkoff_burst:10`
comes before `checkoff_burst:9`. The cursor holds the sort key
of the page's last entry and the next page starts after it; `next_cursor` is
`null` on the last page. A new entry has a newer time and sorts ahead of any
cursor, so walking the pages shows each existing entry once. Other query
parameters are ignored; a repeated `cursor` or `limit`, a limit out of range
or a malformed cursor is a 400.

## Tests

```sh
cargo test --manifest-path rust/Cargo.toml -p pp-storage --test farm_log
cargo test --manifest-path rust/Cargo.toml -p pp-storage --lib farm_log
cargo test --manifest-path rust/Cargo.toml -p pp-api --test checkoff_bursts_http
cargo test --manifest-path rust/Cargo.toml -p pp-core --lib client_routes_match_registrations
npm --prefix web run check --workspace @print-partner/rust-client
```
