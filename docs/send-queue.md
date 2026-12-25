# Printer send queue storage (GRE-1208)

The Rust send queue (GRE-365) keeps its items in the `printer_send_queue`
table. Node keeps them as one JSON array in each tenant's `printer.send_queue`
setting. This page covers the storage half: the table, how Rust reads a queue
Node left behind, and when the items move. The
Rust-only launcher opens the writer that moves them. The
storage writes come first below; the send routes and the upload worker that
sends to printers (GRE-365) follow in [Routes](#routes-gre-365) and
[Upload worker](#upload-worker-gre-365-gre-1215).

## Route and worker transition receipt (GRE-2000)

The [whole-runtime cutover](adr/0010-whole-runtime-cutover.md) moves the
queue and upload worker together onto a separate Rust-owned copy. Node
still owns production. The receipt below exercises the replacement
runtime, not the old mixed-runtime worker fence. It does not change
ownership, the rebuild gate, or either runtime's disk format.

### Compatibility boundary

The [archived compatibility ownership inventory](history/reviewed-operation-resources.md)
grouped these Node handlers with `job.printer-upload`, startup
reconciliation, missing-job reconciliation, shutdown interruption and
the legacy self-host exports migration. The queue prefix in the table
stands for both `/printer-send-queue` and
`/api/v1/printer-send-queue`.

| Node route or job | Rust-only boundary |
| --- | --- |
| `GET` and `POST` at the queue prefix | Read and stage with `GET` and `POST /api/v2/printer-send-queue`. Staging does not enqueue an upload. |
| `POST {queue}/{id}/dispatch`, `POST {queue}/drain` | Send now and Send ready at the corresponding `/api/v2` routes each claim a queue row and create its durable upload job. |
| `DELETE {queue}/{id}` | Remove at the corresponding `/api/v2` route cancels a queued item, not an acknowledged send. |
| `POST /jobs/printer-upload`, `POST /api/v1/jobs/printer-upload` | No replacement direct-write alias. Stage first, then take an explicit queue send action. |
| `job.printer-upload` and reconciliation participants | The Rust-only launcher starts one `SendWorker`. Unknown effects require reconciliation by the exact upload job ID; they do not run again. |

The legacy paths are not mounted by the Rust-only product. An authenticated
request to one cannot enqueue, claim, or cancel work, and is not proxied
to Node. This is not a claim that an unchanged Node client works against
Rust. The Farm and Production UI use the Rust route family.

### What the fixture checks

The receipt starts the Rust-only launcher with the same disposable
directory on three successive opens and points its unused Node path at
a nonexistent executable. All printer hosts in the fixture are loopback
simulators. It sends an identical multipart upload to the legacy Add
and direct upload paths and probes the legacy read, dispatch, drain and
delete routes with a real staged item ID. The Rust queue and job list
stay identical before and after every batch of legacy requests.

- Add and Remove create no upload job and make no effect request. A
  cancelled queue item is not picked up by a later drain. A
  printer-filtered drain claims only the eligible item for that printer,
  creates a `printer-upload` job, and sends exactly one upload-only
  request. Cancelling that acknowledged item is refused.
- Send now for the other item creates the same kind of durable job. The
  simulator drops the reply, so the queue and its job keep the unknown
  outcome across restart. Send now refuses redispatch and Send ready
  creates no work. Neither path repeats the upload.
- Rust refuses reconciliation using the other item's job ID. An answer
  using the correct ID records the user's report that it printed and
  keeps the queue item and job across another restart, without making up
  a printer confirmation or result. Repeating the answer is refused;
  the simulators record only the original two uploads, with no start.

Run the receipt and the neighboring Moonraker and PrusaLink launcher
tests with:

```sh
cargo nextest run --locked --manifest-path rust/Cargo.toml -p pp-core \
  --test runtime_m0 --no-tests=fail \
  -E 'test(send_queue::)'
```

[GRE-1999](https://linear.app/greetz/issue/GRE-1999) tracks the remaining
transition evidence, including the wider startup, shutdown and
compatibility decision for the old aliases. This fixture does not
rehearse the data import or grant approval to switch production.

### Legacy self-host export paths

The Node self-host startup migration moves eligible flat exports into
`exports/tenant-default` but leaves both copies when a destination already
exists. The one-time Rust import keeps the flat and tenant-relative paths
as stored on disk. It rebases each queue row to the same relative path in
the Rust copy; Rust startup does not rerun the Node migration or replace one
file with another that has the same name.

The GRE-2022 launcher test gives flat and tenant-scoped copies of the same
filename different bytes. Each explicit Send now uploads the exact bytes
selected by its row, without starting a print. A missing flat path is
refused even when the corresponding tenant file exists. No uploads run on
import or restart. Successful cleanup removes only the two dispatched
staging directories from the Rust copy. The unrelated flat and tenant
files and the original Node installation are unchanged. This uses
synthetic schema 34 data and a loopback PrusaLink fake; it does not change
the production startup path or claim parity for the Node startup migration.

Only the importer reads the stopped Node installation; the Rust launcher
opens the separate copy.

```sh
cargo nextest run --locked --manifest-path rust/Cargo.toml -p pp-core \
  --test runtime_m0 -E 'test(send_self_host_exports::)'
```

## Schema 44

The 43 to 44 step installs the table and its index from
`pp-storage/src/send_queue/schema.sql`, validates them and stamps 44 in one
transaction, after a `pre-schema44.db` copy like every step through
`LAST_COPIED_STEP`. It alters no table Node uses. Preflight refuses the table
in a database below 44, every open checks its SQL against the reference, and
the Node schema-parity comparison omits it, as it omits the other Rust-only
tables.

| Column | Meaning |
| --- | --- |
| `tenant_id`, `id` | Primary key. The tenant and the item id are Node's, unchanged. |
| `position` | Stored order within the tenant, unique per tenant. |
| `filename`, `artifact_path`, `printer_id` | Required, as Node's `parseItem` requires them. `printer_id` is the fleet printer id string Node stored. |
| `profile_id` | The Build, null or a positive integer. |
| `match`, `wait_for_idle`, `start` | Node's send options. |
| `state` | `queued`, `sending`, `done`, `error` or `cancelled`. |
| `checkoff_units` | Null or a JSON array of `{part_id, unit_index, object_name?}`. |
| `upload_job_id`, `error`, `host_name` | Null or non-empty text. |
| `created_at`, `updated_at` | Node's ISO timestamps. |
| `estimated_duration_seconds`, `estimated_grams`, `filament_color_id` | Schema 58 (GRE-2227), null on rows written before it. The slicer's print time and grams read from the staged file when the item is added, and the filament every linked unit's Part names ([Schedule estimates](storage.md#schedule-estimates)). |

A partial unique index, `printer_send_queue_one_sending`, allows at most one
`sending` item per tenant and printer, the rule Node's dispatch checks before
it claims an item.

## Reading a queue Node left

While a tenant's `printer.send_queue` setting row exists, every Rust reader
reads the setting exactly as before and the table holds nothing for that
tenant. Once the setting is gone they read the table, which
`send_queue::rows` returns in Node's item JSON shape, so each reader keeps its
own Node-compatible parsing:

- the farm reads (`GET /api/v2/printer-send-queue` and the match suggestion
  evidence), [Farm reads](farm-reads.md)
- Build History's send entries and the farm log's send entries
- the Build context's production counts
- Accept's production check and its Required-unit remap, which writes the
  remapped `checkoff_units` back to the table rows, or to the setting while
  the setting exists

The import does this move itself, before any Rust process opens the folder.
It deletes `printer.send_queue` after copying its items into the table,
rewrites an `artifact_path` that lies under the Node folder onto the
destination, and stores `queued` and `sending` items as `error`. `queued`
uses the not-started text, so nothing was sent and Send now is still allowed.
`sending` uses the interrupted text, so the printer outcome stays unknown.
No upload job is created, and `recover` does not see a queue left in the
setting. See [Checkoff and the send queue](node-import.md#checkoff-and-the-send-queue).

## When items move

`WriterOwner::open` runs `send_queue::recover` after job recovery, in one
immediate transaction. The writer opens only after the ownership marker
decision has given the directory to Rust, and Node refuses a database at
schema 44, so no Node process writes the setting afterwards.

1. For each tenant with the setting, if the setting is a clean queue, every
   item is inserted in stored order and the setting row is deleted. Clean
   means a JSON array whose every item Node's `parseItem` keeps whole: a
   known state; a non-empty id, file name, artifact path and printer; no
   duplicate id; a `profile_id` that is null or a positive integer; and
   `checkoff_units` that are null or an array of whole coordinates. Text is
   trimmed and `error` cut to 500 characters, as `parseItem` does, and a
   missing time is stamped with the open time, as Node stamps it on load.
2. A queue that is not clean stays in the setting and keeps being read from
   there. Moving it would drop or change items that Node or Accept reads, and
   Accept still refuses such a queue as it does today. The only rewrite is the
   one Node's own restart makes: each `sending` item becomes `error` with
   the interrupted text below. A value that is not a JSON array, or holds no
   `sending` item, stays byte for byte.
3. A tenant whose table already holds items keeps both: the setting is read,
   and the rows are never merged with it.
4. Each tenant moves inside its own savepoint. If the table refuses an item
   (for example an id over 128 characters), that tenant's inserts roll back
   and its setting stays, as in item 2; startup and the other tenants are
   unaffected.
5. A `sending` item moves as `error`, and every `sending` row already in
   the table becomes `error`, with Node's
   `INTERRUPTED_PRINTER_SEND_ERROR` text and a new `updated_at`. The process
   that started the upload is gone, so the outcome is unknown; the item is
   never sent again automatically, and only the user may send it again.

A second open finds no setting and no `sending` item, and changes nothing.

An item dispatched by Rust (below) also has a Rust `printer-upload` job.
Job recovery runs first: an upload whose effect was admitted needs
reconciliation, and its item becomes `error` with the interrupted text. Then
every remaining `sending` item becomes `error`, and its upload job, which job
recovery queued again because nothing reached the printer yet, is failed. That
item says `Interrupted by process restart before the upload began. Nothing was
sent to the printer. Send now sends it.`, and the upload never starts on its
own.

**Rust launcher shutdown receipt (GRE-2014).** The loopback proof dispatches
through the mounted queue. An upload acknowledged during shutdown keeps
its receipt after restart. An upload whose body reached the fake but
whose reply stays blocked past the drain bound keeps the admitted intent
and recovers as unknown on the next open. The same job ID and uncertainty
survive another open; neither the interrupted send nor an item that was
only queued is sent automatically. The later reconcile and dispatch are
separate, explicit actions, and the fake records no start request.

This receipt covers the Rust worker's lifecycle, not the Node migration
or production ownership switch. Run it from the repository root:

```sh
cargo nextest run --locked --manifest-path rust/Cargo.toml -p pp-core \
  --test runtime_m0 -E 'test(send_shutdown::)'
```

## User actions (GRE-365)

`pp_storage::send_queue::writes` holds the queue's writes. Each request is one
writer transaction, authenticated like a job enqueue, and only an accepted
write commits.

| Request | Effect |
| --- | --- |
| `Add` (Add to queue, GRE-1227) | Writes a `queued` item last in stored order for a file the route staged, with a new UUID, Node's defaults (`match` `pinned`, `wait_for_idle` true, `start` false) and the normalized `checkoff_units`. Refused with 404 `Profile not found` when the Plan is not the user's, and with the Farm refusal below when Farm is off for that Plan. It creates no job and wakes no worker. |
| `Admit` | Authenticates only, so the route refuses a bad credential before it reads an upload. |
| `Dispatch` (Send now, and each item Send ready picks) | A `queued` or `error` item becomes `sending` and gets a new durable `printer-upload` job, with its file, printer, start choice, Build and Checkoff units, in the same transaction. Refused with 409 `Item is not dispatchable` for another state, 409 `Item changed concurrently` while another item is `sending` to the printer, 409 `send_moved` when the item has moved off the printer the request names, which is the one the route selected and checked (GRE-2491, GRE-2551), and 409 `Another send to this printer is still unresolved` while any other job holds the printer. |
| `Reconcile` | The user's answer for an item whose last send has an unknown outcome; see below. Otherwise 409 `This item has no send with an unknown printer outcome`. |
| `Remove` | A `queued` or `error` item becomes `cancelled`; otherwise 409 `Item not cancellable`. |
| `Missing` | A `queued` or `error` item whose staged file is gone becomes `error` with Node's `Artifact file missing on disk`. |
| `Get`, `Ready` | The item, or up to 8 `queued` items in stored order (optionally for one printer), as Node's dispatch and drain read them. `Ready` answers the first item's Farm refusal instead, so the drain refuses as a whole. |

An unknown id is 404 `Queue item not found`. A tenant whose queue stayed in
the legacy setting gets 409 for every request; that queue is only read.

The job settles its item in the transaction that saves the job: a finished or
uploaded-only job makes it `done`; a failed job makes it `error` with the
job's reason (`Upload failed` when it has none); a cancelled one `Send
cancelled`; and a job whose printer outcome is unknown makes it `error` with
the unknown-outcome text. That includes an attempt whose lease expired while
the process kept running: only startup recovery uses the interrupted text. An
attempt whose lease expired before any effect was admitted is never queued
again: the job fails, and its item is `error` with `NOT_ADMITTED_ERROR`
("The send did not start because storage could not admit it. Nothing was sent
to the printer. Send now sends it."), so the upload never starts minutes later
without a user action.

## Unknown outcomes

A send's outcome is unknown when its Rust upload awaits reconciliation, or,
for a send Node started, when Node's restart marked it interrupted. Such a job
keeps its printer reserved, so nothing else is sent to that printer, and
nothing is resent automatically:

- `Dispatch` and `Missing` on the item are refused with 409 and problem code
  `send_outcome_unknown`.
- `Reconcile` names the send it answers for with `job_id`, the item's
  `upload_job_id`. An answer for any other send, or none, is refused with
  409 and problem code `send_changed`, so a late answer from a stale view
  never closes a newer send. With `printed: true` it makes the item `done`. The job succeeds,
  with the printer's receipt as its result, only when a kept receipt proves
  the send (the upload, and the start when the item starts the print), as
  the generic job reconciliation requires. Without that proof the job fails,
  and its reason says the user reported it printed and which receipt the
  printer never gave: the upload's, or only the start's. With
  `printed: false` it marks the job failed and leaves the item `error` with `You reconciled this send: the printer did not print it. Send
  now sends it again.` The answer is stored in
  `durable_job_reconciliations` as `UserPrinted` or `UserDidNotPrint`
  against the last effect, and the printer is free. Neither answer sends; a
  new send needs a new Send now.
- `Remove` never sends, so it marks the unresolved job failed with `Removed
  from the send queue after the printer outcome was unknown` and frees the
  printer.

A send Node started has no Rust job, so until it is reconciled or removed
its item reserves the printer: dispatching another item to that printer is
refused with `Another send to this printer is still unresolved`. Its answer
only changes the item.

If a queue-owned upload leaves reconciliation through the generic job
reconciliation instead, the job's new state still settles its `error` item:
a confirmed success makes it `done`, so it is never sent twice.

A receipt kept from an attempt whose authority was refused counts as
confirmed when the user says it printed. Otherwise the receipt is moved into
the reconciliation record, which keeps it as evidence.

## Routes (GRE-365)

`pp_api::send_queue` serves the user actions in the Rust-only runtime, under
`/api/v2`, behind the accepted gate (loopback, exact
Host and Origin, and a session or API key). `pp-core` mounts them with the
status routes.

| Route | Answer |
| --- | --- |
| `POST /printer-send-queue` (Add to queue) | 200 `QueuedSendReceipt` with `state: "queued"`. A `multipart/form-data` upload; see [Add to queue](#add-to-queue-gre-1227). |
| `POST /printer-send-queue/{id}/dispatch` (Send now) | 200 `SendNowReceipt`. Body `SendNowRequest`, `{"printer_id": "<the printer the user saw>", "connection": "<its integration.connection>" or null}`. When the item is on another printer by now, 409 `send_moved` and nothing is sent (GRE-2551). When `connection` is a string and the printer has another one by now, 409 `send_connection_changed` and nothing is sent; see [A start that was confirmed](#a-start-that-was-confirmed-gre-2554); a body that is not that shape, or names no printer or two, is 400. `"force": true` skips the idle check; the replacement UI never sends it. |
| `POST /printer-send-queue/drain` (Send ready) | 200 `{results: [{item_id, job_id} or {item_id, error}]}`, or one 403 `FEATURE_DISABLED` / 500 `FEATURE_TOGGLES_INVALID` when Farm refuses a ready item. Optional `printer_id` must be a non-empty string. |
| `POST /printer-send-queue/{id}/reconcile` | 200 `QueuedSendReceipt`. Body `ReconcileSendRequest`, `{"printed": true|false, "job_id": "<upload_job_id>"}`; `job_id` may be omitted or null only when the item has no `upload_job_id`. A `job_id` for another send is 409 `send_changed`; a body that is not that shape is 400. |
| `DELETE /printer-send-queue/{id}` (Remove) | 200 `QueuedSendReceipt`, and the item's staged directory is deleted. |
| `POST /printer-send-queue/checkoff-preview` | 200 `SendUnitsPreview`. A form with `profile_id` and the file; see [Checkoff units a send links](#checkoff-units-a-send-links-gre-1896). It writes nothing. |

`QueuedSendReceipt` is `{item}` and `SendNowReceipt` is `{item, job_id}`,
where `item` is the `QueuedSend` the queue read lists
([Farm reads](farm-reads.md#checkoff-results-unmatched-prints-and-the-send-queue)):
it has the item's `error`, `upload_job_id` and computed `outcome_unknown`, and
leaves out the staged file path, host name, match and Checkoff units. These
four routes are `addQueuedSend`, `sendQueuedNow`, `reconcileQueuedSend` and
`removeQueuedSend` in the generated client (`pp_api::send_queue::CLIENT_ROUTES`);
Send ready answers untyped JSON and is not in the client. Add has no request
DTO because its body is a form.

Send now checks storage first, so an unknown outcome is always 409
`send_outcome_unknown`. Storage also requires the Farm feature for the item's
Plan, or for the user when the Plan is gone, as Node's
`storedQueueAdmissionProblem` does: 403 `FEATURE_DISABLED` when it is off and
500 `FEATURE_TOGGLES_INVALID` when the stored toggles cannot be read. Send
ready checks Farm once over the items it would send, before it sends any, and
answers that one problem for the whole request instead of a 200 with per-item
errors, as Node's drain route does. Then Send now checks the printer without
contacting it:

- the file name must end in `.gcode`, `.bgcode` or `.gco` (400);
- if a confirmed start now points to a different supported host, Send now
  answers 409 `send_connection_changed` and leaves the item queued, even
  when the staged file is missing (GRE-2586);
- the staged file must be under `exports` in a `printer-uploads` directory
  (400 `Invalid artifact path`). A missing file makes the item `error` with
  `Artifact file missing on disk` and answers 409;
- the printer must be in the fleet (404) and be linked to an enabled
  Moonraker or PrusaLink host (400);
- an item with `wait_for_idle` needs the status watcher's latest state to
  be idle or complete, unless the request forces it (409 `Printer is printing
  — wait for Idle or force dispatch`). The state must come from the host's
  present address: the watcher follows an edited address about a second late, and
  until then the state is unavailable. Moonraker and PrusaLink hosts have
  watchers here (PrusaLink since GRE-1175); any other kind needs `force`.

Send ready does the same for each queued item it reads (up to 8), sends at
most one per printer, and skips an item refused with 409, such as one moved to
another printer after Send ready picked it. That item stays as
it is, except an item whose staged file is gone, which becomes `error` as in
Send now. Any other refusal is listed as `{item_id, error}`.

## Moving queued items (GRE-1029)

Move, Bulk move and Reorder change only a `queued` item's printer or its place
in its printer's queue. Each runs in one writer transaction, writes only
`printer_send_queue` rows, the queue version, its undo record and one farm log
entry, and never enqueues a job, prepares a send or contacts a printer.

**Queue version.** The tenant's `printer.queue_version` setting is a
whole number, 0 until the queue first changes. Every committed change to the
tenant's items raises it: Add, Send now, Remove, Reconcile, a missing file,
an upload settling, a restart interrupting a send, Accept remapping units,
and a move or reorder that changes a row. `GET /api/v2/printer-send-queue`
returns it as `version`, which stops at 2^53 - 1 so JSON clients read it exactly. The schema marks `version` optional only so older
clients' queue fakes still parse; the server always sends it. A move or
reorder whose `expected_version` is not the current version is 409
`version_changed` and changes nothing.

**Same profile.** A queue item is a file sliced for its printer. It moves only
to a configured printer with the same model (trimmed, any case), bed width,
depth and height, and `preset_id` as its current printer. Otherwise it is
`profile_mismatch` and stays byte for byte as it was. An item whose printer is
no longer configured has no known profile and does not move. Re-slicing for
another printer is a new export, not a move.

| Route | Answer |
| --- | --- |
| `POST /printer-send-queue/items/{id}/move` | Body `{target_printer_id, expected_version}`. 200 `QueueMoveReceipt`, `{item, version, undo_token}`; the item goes after every other item. Refused with 409 `version_changed`, 404 `printer_unknown` (target not configured), 404 `not_found`, 409 `not_queued` (sending, sent, failed or removed) or 409 `profile_mismatch`. Moving an item to its own printer changes nothing. |
| `POST /printer-send-queue/move` (Bulk move) | Body `{item_ids, target_printer_id, expected_version}` with 1 to 200 ids; repeats count once. 200 `BulkMoveReceipt`, `{moved, skipped: [{id, reason}], version, undo_token}`. Items that can move do, in the order given; the rest are skipped with `not_found`, `not_queued` or `profile_mismatch`. `version_changed` and `printer_unknown` refuse the whole call. |
| `POST /printer-send-queue/items/{id}/position` (Reorder) | Body `expected_version` plus exactly one of `position` (0-based index among the printer's queued items, this one included), `before_id` (another queued item of the same printer) or `to_top: true`. 200 `QueueMoveReceipt`. The printer's queued items trade the positions they already hold, so no other printer's item moves and the printer never changes. No place, two places, `to_top: false` or a place outside the queue is 400 `invalid_position`; a missing item is 404 `not_found`. The order is stored and survives a restart. |

Every route checks the session or API key before it reads the body, so a
missing or wrong credential is 401 even for a malformed body. Bodies refuse
unknown keys with 400. The version rises only when a row changes; a call that
moves nothing answers the version it was given. A corrupt stored version is a
storage error, never read as 0.

## Requeue and Undo (GRE-2234)

Requeue queues an ended item again; Undo takes back the last Move, Bulk move,
Reorder or Requeue. Neither enqueues a job, prepares a send or contacts a
printer.

| Route | Answer |
| --- | --- |
| `POST /printer-send-queue/items/{id}/requeue` | Body `{target_printer_id?, expected_version}`; the item's own printer when `target_printer_id` is absent. The item must be `done`, `error` or `cancelled`. 200 `QueueMoveReceipt` with the new item: a new id, `queued`, after every other item, with the original's file name, plan, match, units, schedule estimates and options. The original stays as it was. Requeue never trims history, even at the 50-item cap, so Undo restores the exact earlier queue; the next other change trims. The new item gets its own copy of the staged file, streamed and only after every check below passed, so a refused requeue copies nothing and removing either item never deletes the other's file. A file over the 64 MiB send limit is 400. Refused with 409 `version_changed`, 404 `not_found`, 409 `not_requeueable` (queued or sending), 404 `printer_unknown` (target not configured), 409 `profile_mismatch` (another profile, or the item's own printer is no longer configured) or 409 `staged_file_missing`: a sent or removed item's file is deleted, so it must be exported again. A file deleted while it is copied is also `staged_file_missing`. |
| `POST /printer-send-queue/undo` | Body `{undo_token}`. 200 `SendQueue`, the whole queue after the undo with its new `version`. The changed items get back their printer, position, host name and `updated_at`; an item Requeue added is deleted, then its staged copy, on one try after the commit. Refused with 404 `not_found` (unknown token), 409 `already_undone`, or 409 `version_changed` when anything changed the queue after the action, an undo included. |

Move, Bulk move, Reorder and Requeue answer `undo_token`, null when no row
changed. Storage records what the action changed under that token in the same
transaction, in the tenant's `printer.queue_undo` setting with the version the
action produced, so a token survives a restart. Only the newest action can be
undone: any later change raises the version. The setting keeps the last 20
tokens, so an older one is still `already_undone` or `version_changed` rather
than `not_found`.

Farm and Today name the last change beside one Undo button. Farm shows it while
the queue loads and when it is empty too. Undo takes back only the change it
named when the press began: if another change replaces it before the key or
button is let go, nothing is undone (GRE-2545).

Both offer it only while it can work. Once one of them has read a queue that is
newer than the change, for example because another window changed it, the button
goes, and focus moves to the queue if it was on the button. A Move, a reorder, a
Re-queue or a Reflow holds Undo back until it is answered. When that answer is
lost or is a 5xx, the change before it can no longer be undone here: the page
says what may have happened and reads the queue again. After a refusal it still
can. Reflow also brings it back after some answers, as its section says.

The core makes a change only at the queue version it was sent for. So an
unanswered or lost change says nothing about one that left a later version:
that one has its Undo, even while the other still has no answer.

The Send queue table says what may have happened above its rows. That stays,
with the focus on **Reload queue** if the Move dialog had it, when the filters
no longer show the plates.

The Move dialog closes by itself once the queue has been read again. Closed
earlier, it leaves the selection and the focus as they are by then, and says
that the plates moved only if nothing was changed or undone since.

## Farm reflow (GRE-1015)

`POST /printer-send-queue/reflow` moves queued items off printers that cannot
print them now onto idle printers that can. It has two modes, tagged by
`mode`. Storage checks the credential before the body is parsed, so a missing
or wrong session is 401 even for a bad body; an unknown mode or key is 400.
Neither mode enqueues a job, prepares a send or contacts a printer.

| Mode | Answer |
| --- | --- |
| `{"mode": "preview"}` | 200 `{mode: "preview", preview_id, queue_version, moves: [{item_id, build_id, filename, from_printer_id, to_printer_id, reason}], skipped: [{item_id, build_id, filename, reason_code, reason}]}`. No queue row and no version changes. |
| `{"mode": "apply", "preview_id"}` | 200 `{mode: "apply", moves, version, undo_token}`: every planned move, or none. 404 `not_found` for an unknown, used or forgotten preview. 409 `queue_changed`, with no row, version, preview or undo record changed, when the queue version or the stored printers differ from the preview's, or the plan made now differs from the previewed one. |

`build_id` is the item's Build (`profile_id`): a queue item records the Build
it was sliced from, not a Plate.

**What both modes read.** The route lists the configured printers on the
reader pool and reads each one's state from the status watchers' cache: idle
(Idle or Complete), busy (Printing, Paused or Error), or offline (anything
else). A printer counts as offline when it has no linked, watched host that
takes uploads, so a status-only Bambu host is offline here even while idle.
When the Spoolman Module is on it reads each spool's filament and its
remaining grams; nothing is known of a spool Spoolman does not report. Weights
are compared in whole micrograms, and a slot's spool and filament ids match
Spoolman's by number, so `spool:07` is spool 7.

**The plan.** A `sending` item, a `queued` item on an idle printer and an item
no printer can take stay. Every item first takes its `estimated_grams` from a
loaded spool of its filament on the printer it is on, or what is left of those
spools when none has enough. A spool id is counted once, even when two slots
name it. Then, in queue order, each `queued` item on a busy or offline printer
goes to the other printer that passes every check below and has the fewest
items so far, ties by printer id, and takes its grams from that printer's spool
instead. The grams it lets go first fill the other items that are short of
them, even when it would move to a printer that names the same spool. So a
known spool an item moves onto has enough for every item of known weight on it.
The passes repeat until one moves nothing. An item that stays keeps the spool
it first took, so where a printer has one filament in several slots, a new
preview after Apply can find a move this one did not. An item whose printer is
no longer configured has no known profile, so it is always skipped. The checks
run in this order:

| `reason_code` | The printer fails when |
| --- | --- |
| `profile_mismatch` | Its profile differs (see [Moving queued items](#moving-queued-items-gre-1029)), or the item's printer is no longer configured. |
| `nozzle_mismatch` | Both printers store a `nozzle_um` and they differ: a file sliced for 0.4 mm does not go to a 0.6 mm printer. |
| `printer_offline` | It is offline. |
| `printer_busy` | It is busy. |
| `wrong_filament` | The item names a filament color and no slot of the printer has it loaded. A Spoolman filament is checked against the one Spoolman reports for the slot's spool, even when the slot stores none or another; without a report, the slot's own filament counts. |
| `spool_too_light` | Every such slot's spool has a known weight, and none has the item's `estimated_grams` left after the items that stay and the moves before it. |

A skipped item's `reason_code` is the furthest check any printer reached, and
its `reason` counts the printers each check stopped, such as `No printer can
take this file: 1 offline, 1 busy`. With no other printer configured it is
`profile_mismatch` with `No other printer is configured`. A move's `reason`
gives both printers' names and says only what was checked. An unrecorded nozzle
size, a file with no recorded weight and a spool of unknown weight pass
unchecked, and the reason says so. So does an item with no recorded filament:
Send records one only when every Part the file's units link to names the same
one, and it does not read the filament the G-code names. Such an item can move
to a printer with nothing loaded.

**Nozzle size.** `PATCH /api/v2/printers/{id}` takes `nozzle_um`, the fitted
nozzle's diameter in micrometres (100 to 2000; 400 is 0.4 mm). No answer
shows it yet: `PrinterConfig` is unchanged. A queue item is a file sliced
for its printer, so the item's nozzle is its printer's. The import still
drops Node's `nozzle_mm`, and the UI does not set `nozzle_um` yet, so until
an edit stores both printers' sizes Reflow does not compare them.

**Storage.** Preview keeps the plan and the version it was made at in the
tenant's `printer.queue_reflow_previews` setting, so a preview survives a
restart; the last 10 are kept. Apply runs in the queue's one writer
transaction: it plans again from the states and weights the route just read,
and refuses unless the version, the stored printers (compared by the SHA-256 of
their setting) and every move, reason included, match the preview. So stored
printers that differ from the preview's in any field, a target that went busy
or offline, and a spool change that alters any move or its reason refuse the
whole plan. A spool change that alters neither, such as one of two matching
spools going missing, does not. It then gives each item its new printer at the
end of the queue with `host_name` cleared, through the same row change Move
uses, raises the version once, records one undo under `printer.queue_undo`, and
removes the preview. A failure after a row changed rolls every row back. A
preview with no moves applies without a version change and answers
`undo_token: null`. [Undo](#requeue-and-undo-gre-2234) with the token restores
every moved item's printer, position, host name and `updated_at`.

An Apply that moves something and an undo each write one [farm
log](farm-log.md) entry; a preview and an Apply with no moves write none.

### Reflow in the UI (GRE-1024)

Farm and Today have a **Reflow the queue…** button beside the queue's Undo,
and `F` opens the same dialog there when single-key shortcuts are on. It opens
with focus on **Keep the plan** and asks for a preview, which it lists:

- each move with its Build, time and grams from `GET /schedule`, the printer
  it leaves, the printer it joins and the core's reason, under a total. A
  plate with no recorded weight or time is counted as such, never as zero;
- each plate that stays, with its `reason_code` in words and the reason;
- a strip for each target printer with the plates it will hold in queue order. The new
  ones are last and say **New**. Beside each plate, or under it on a phone, is a line as
  long as its print time, on one scale for every printer. A plate with no recorded time
  says so and has no line.

Printer names, times and grams come from a `GET /schedule` made after the preview,
and the dialog shows the plan once both are read. When the schedule cannot be read
it says so, leaves times and grams out, and names each printer by its ID: the name
the page has can be an old one. The strip is left out then too. Two printers of one
name have their ID beside it.

**Apply reflow** is the one confirm. It becomes the queue's last change, so
the Undo button and Ctrl+Z take it back in one step. On `queue_changed` nothing
moves, the dialog says so and offers **Preview again**. When the answer is lost, or
is any other 5xx or any 404, it says the plates may have moved: a browser sends a
request again by itself when a kept connection drops, and the core applies a preview
only once. When the core is too busy to take the request, the dialog says so and to
check the queue, because an earlier try may have gone through. After that answer or a
404, the change before it can be undone again once the queue has been read and is
still at the version which that change left. While the queue cannot be read, the page
tries again every 5 seconds until it can. The outcome shows
at once, without waiting for that read, and the dialog stays open if the queue has
emptied. It sits beside the buttons, which stay in view under a long plan. When the
plate that has focus leaves the page, focus goes to the Reflow button. An Apply or an Undo pressed offline fails and is
never kept to send later. Farm shows the Undo step even while the queue is still
loading. You can close the dialog or leave the screen while an Apply is running.
Farm and Today then say that it is still being applied, start no other Reflow
and undo nothing before its answer. When it failed or its answer was lost, they
say so, with the time you pressed Apply, until you dismiss that or apply a Reflow
again. After any other lost answer the change before it can no longer be undone here,
because the Reflow may have followed it. The dialog never sends a file to a
printer.

A press never carries over into another action (`frame/press.ts`): Enter held on
Apply, or a double click on it, does nothing to the queue behind the dialog, where
a reorder would replace Reflow's Undo. When a new plan appears,
the buttons can move, so for 800 ms a press where the last one was does nothing:
a second press on **Preview again** cannot apply a plan nobody has read. Neither
can Space held on Apply since before the plan came.

## Checkoff units a send links (GRE-1896)

A send links the Required units it prints, so its Printer Checkoff link
covers them and the upload records the slicer's grams estimate
([Spoolman](integrations/SPOOLMAN.md)). The core reads the units from the
file itself (`pp_domain::sliced_objects`), by Node's send-flow rule
(`parseSlicedObjects.ts` and `proposeCheckoffFromObjects.ts`):

- **Object names.** Text G-code is read one line at a time, each in time
  linear in its length: PrusaSlicer's `objects_info` (every placed copy) when
  present, otherwise EXCLUDE_OBJECT_DEFINE, M486, `; printing object` and
  Cura `;MESH:` labels, each distinct name once. A label repeated on every
  layer counts once; a file with more than 10,000 distinct names is
  `too_many_objects` and links nothing. Binary G-code is walked block by
  block (libbgcode's specification): the header must be version 1 and be
  followed by at least one block, the CRC32 of each block must match, and
  Deflate blocks must inflate to exactly their stated size, at most 64 MiB a
  block and 512 MiB in all, checked before each block is inflated.
  Thumbnails are skipped, metadata blocks give only their `objects_info` key,
  and only G-code blocks give toolpath labels. A metadata or G-code block in
  Heatshrink or MeatPack makes the file `unsupported` unless readable
  metadata held `objects_info`; a structural or checksum error makes it
  `unreadable`. Neither links a unit.
- **Units.** Only units of included Parts not yet printed are candidates,
  in the Checkoff tab's order. A name that is a Required unit's object name
  (Print Partner's 3MF export, `bracket__ppu_<token>`) takes that unit, as
  Node's accepted attribution does. Then a unique export-style name
  (`bracket_02`) takes that unit, and every other name the next free unit of
  the one Part whose file name it matches by path, file name, unit suffix or
  a close spelling. A name that matches nothing, or two Parts, takes none.
- **What one send carries.** Units are stored as `checkoff_units` stores
  them: object names without control characters, trimmed and cut at 200
  UTF-16 units on a whole character. One send links at most 1,000 units in
  at most 48 KiB of that JSON, which keeps the printer-upload job under its
  64 KiB payload limit. A file whose matched units are over that is
  `too_many_units` and links none, so the preview, Add and Send now agree.

`POST /api/v2/printer-send-queue/checkoff-preview` takes the same form's
`profile_id` and file and answers `SendUnitsPreview`: `file` (`read`,
`unsupported`, `unreadable`, `too_many_objects` or `too_many_units`),
`unit_count`, `parts` (`part_id`, `filename` and `count`, in the order
matched), the `unmatched` names and a `binding`: a SHA-256 over the Build,
its Accepted Plan revision digests and the units linked. It is limited to 30
requests a minute, answers 404 `Profile not found` for a Build the caller does
not have, and writes nothing.

Add with `link_checkoff`, the preview's `binding` as `checkoff_binding`, and
no `checkoff_units` runs the same read and match on the bytes it stages and
stores those units only when their binding is the same. Otherwise, because a
unit was printed or the Accepted Plan changed since the preview, it answers
409 `send_units_changed` and stages nothing, and the sheet reads the preview
again. The queue write checks once more, in its own transaction, that the
Accepted Plan revision is unchanged and that no linked unit is printed; a
Checkoff that lands between the route's read and that write gets the same 409,
and the staged file is deleted again. `link_checkoff` without `checkoff_binding` is 400. When the Accepted
Plan cannot be read, Add answers 503 `Could not read this Build's Checkoff
units, so nothing was queued` and stages nothing.

## Add to queue (GRE-1227)

`POST /api/v2/printer-send-queue` is Node's `POST /printer-send-queue`. It only
stages a file and writes a `queued` row; it never sends. Send now and Send
ready stay separate user actions. The form is read under Node's limits: one
file part named `file` or `gcode` of up to 64 MiB (413 `Print file exceeds the
64 MiB upload limit`), up to eight fields cut at 64 KiB, and 10 requests a
minute. The fields are Node's: `printer_id`, `profile_id` or `plan_id`,
`start` (`1`, `true` or `yes`), `wait_for_idle` (off for `0`, `false` or `no`),
`match` (`pinned` or `compatible`) and `checkoff_units` (a JSON array; invalid
or repeated units are dropped), and Rust's `link_checkoff` (`1`, `true` or
`yes`; see [Checkoff units a send links](#checkoff-units-a-send-links-gre-1896)).
A `checkoff_units` field that is blank, is not a JSON array, or was cut at
the 64 KiB field limit is 400 `checkoff_units must be a JSON array of at most
64 KiB`, and one with more units than one send carries is 400; Node stored no
units for the first three. Only an omitted field means no units. The route answers in this order:

1. 401 before it reads the body when the credential is not valid;
2. 415 for a body that is not `multipart/form-data`; 400 `Only one G-code
   file is allowed` for a second file part;
3. 400 `printer_id is required`, then `G-code file required`, then `Only
   .gcode / .bgcode / .gco files can be sent to a printer`, then `Pick a plan
   to bind this send (profile_id required)`;
4. the printer: 404 `Fleet printer not found`; 400 `Printer is not linked to
   a host. Link a Moonraker or PrusaLink host in Settings.`; 400 `Linked
   printer host was not found` for a missing or disabled host; and 400 `Queue
   is not supported for <type>` for any host the upload worker cannot send to
   (anything but Moonraker and PrusaLink);
5. the file is written to `exports/printer-uploads/<random>/<name>`, where
   `<name>` is Node's sanitized base name with `:` replaced by `_`, so a
   Windows drive prefix cannot move the file out of that directory;
6. storage's `Add`: 404 `Profile not found`, or the Farm refusal. The staged
   directory is deleted again unless the item was written or storage's
   outcome is unknown (commit unknown, or the reply lost after admission),
   since the item may then exist.

Known differences from Node, provisional (GRE-1227): Node checks the Plan
before the printer, so with both wrong Rust answers the printer refusal
first. Node answers a Bambu host with 403 `FEATURE_DISABLED` while the Bambu
Module is off and 400 when it is on; Rust always answers 400, since no Bambu
send exists. Node reads `profile_id` and unit numbers with `Number()`, so it
also takes forms such as `"0x10"`; Rust reads decimal numbers, and units only
as JSON numbers, so a unit written as `4.0` is dropped. A disabled linked host
is refused with `Linked printer host was not found`; Node queues for it. A
file name that is only spaces answers 400 `Could not enqueue item` before the
printer, Plan and Farm checks; Node answers it after them. Node's add route
leaves `@fastify/multipart` limit errors to Fastify's default handler, so a
second file part or a ninth field is 413 `reach files limit` or `reach fields
limit`, and an oversized file is probably 413 `request file too large`; Rust
answers the texts above, and 400 `That upload could not be read` for a ninth
field or a field named after an `Object.prototype` member.

## Upload-only preference (GRE-366)

The Rust-only send queue stores a tenant's opt-in upload-only preference as a
JSON boolean in `app_settings` under `printer.upload_only`. A missing setting
means disabled. It has no schema migration, timer or dispatcher of its own.

- `GET /api/v2/printer-send-queue/settings/upload-only` returns
  `{"enabled":false}` when the preference is absent.
- `PUT` on that same route requires `{"enabled":true}` or
  `{"enabled":false}` and answers the stored value in the same shape. Strings
  and numbers are refused with 400. Both routes use the existing
  session/API-key admission and default-off rebuild gates. They are not in the
  generated `rust-client` yet.
- With the preference enabled, Add stores `start=false` regardless of the form,
  and Send now / Send ready force the queue row and its immutable job payload to
  `start=false`, including rows queued before enabling it. The worker can admit
  only an upload effect for that payload; combined-start and separate-start
  effects are refused. Moonraker receives no print-start request; PrusaLink
  receives `print-after-upload: ?0`.
- A mode change sends nothing, creates no job and wakes no worker. Dispatch is
  still an explicit user action. Disabling the preference never upgrades an
  already confirmed upload-only job to upload-and-start. Changing the preference
  does not rewrite a send already dispatched or running.
- Interrupted uploads keep the existing uncertain-outcome/reconciliation rules.
  Neither an idle worker tick, restart nor mode change resends them. A damaged
  stored preference refuses a dispatch instead of guessing a send mode.

Tests named `ticket_t_27` cover persistent defaults and tenant isolation,
HTTP admission, explicit drain/dispatch, forbidden start effects, idle timers,
and interruption/restart. Driver traffic uses only pp-testkit loopback printers;
request receipts assert no start command and PrusaLink's upload-only header.
The preference has no replacement-UI control in this backend slice.

## Upload worker (GRE-365, GRE-1215)

`pp_core::send_worker::SendWorker` is the only code that uploads to a
printer, and only `printer-upload` jobs that a dispatch enqueued. It starts
with the Rust-only runtime. When idle it waits for a dispatch to wake it, or
30 seconds for an attempt whose lease expired, so it does not poll storage.
Shutdown lets an upload in flight finish for up
to the mutation drain bound. For each job it:

1. checks the job's original authority, resolves the host, refuses one other
   than the send was checked against, and reads the staged file (at most
   64 MiB);
2. admits one effect (`printer_upload`, or `printer_upload_and_start`)
   before any request. Storage admits it only while Farm is still on, so a
   send whose Farm was turned off after Send now fails with `Feature farm is
   disabled.` and contacts no printer;
3. sends once through the Moonraker or PrusaLink driver. An upload-only send
   never calls `print/start`. PrusaLink gets one bodyless `GET
   /api/v1/status` for the Digest challenge, then one `PUT
   /api/v1/files/<storage>/<name>` (storage `usb` unless pinned) with
   `print-after-upload: ?1` for a send with Start and `?0` without, so a
   PrusaLink start is never a second request. A confirmed send finishes the
   job with the printer, host and remote path, creates the Build's Checkoff link, and
   deletes the staged directory, as Node does. A failed label read falls back
   to the printer id and `Printer`, and a link Node would not create is
   skipped, so a send the printer confirmed always finishes. When the file states the
   slicer's filament estimate (see below), the job result carries it as
   `filament_estimate_g` (and `filament_grams_per_mm` when the file states a
   length too), and the same transaction records both for the link in
   `print_link_grams` with basis `estimated`, covering the link's Checkoff units. A definite refusal, including
   a start the printer refused after the upload, denies the effect, so the
   job fails, the item is `error` with the reason, and the printer is free.
   An unknown outcome (for example a connection closed with no answer) leaves
   the job awaiting reconciliation. Nothing is retried.

The dispatch stores which host it checked in the job, as a digest of the
host's type, id and address (`checked_host`, GRE-2492). If the printer is
linked to another host by the time the worker runs, or that host has another
address, the send fails with "The printer's host changed after this send was
checked" and contacts neither host. Send now then checks the new host. A new
name or credential does not stop a send. A job stored before `checked_host`
existed never uploads: startup settles it as a send that did not begin, and the
worker refuses it too.

A job that fails before the effect (unlinked printer, another host, missing or
foreign file, an authority or effect admission that storage refuses) fails with its
reason at once and contacts no printer, so its item is `error` and the
printer is free. Shutdown stops claiming new uploads before the gateway
drains. A claimed upload that has not started when shutdown begins fails
with "Print Partner was stopping" and contacts no printer. The worker checks
before the effect is admitted and again after, denying the admitted effect.
Status checks before Send now never trim the queue's terminal history. A
host that is not Moonraker or PrusaLink fails with "Upload is not supported
for <type>".

### A start that was confirmed (GRE-2554)

Someone who confirms a start stood at one machine. `integration.connection` in
the printers read ([Farm reads](farm-reads.md#printers)) names that machine: it
is the same digest as `checked_host`, so it changes when the printer is linked to
another host or its host gets another address, and not when a name or credential
changes. The page sends back the connection it saw when the question opened.
Send now compares it with the printer's current connection before checking the
staged file, reading the host's status or claiming the item. If the connections
differ, Send now answers 409 `send_connection_changed`. It creates no job,
contacts no printer and leaves the item unchanged. If they match, the usual
file checks apply. A job carries the checked connection so the worker can
refuse a later change.

`connection` is null, or left out, when nobody confirmed a machine. The UI does
that for Upload only, and Send ready never compares one. Such an item goes to its
printer's present address, so a corrected address reaches files that were already
waiting.

### Lost printer start reply (GRE-2028)

The Rust-only launcher rehearsal stages two disposable files for a loopback
Moonraker fake. Staging sends nothing. Only Send now makes the fake receive
one upload, accept it, and receive one start for that filename. The fake
accepts the start but closes the connection without replying.

The original job keeps its admitted upload-and-start intent and staged bytes
and awaits reconciliation. Across restart, neither Send ready nor Send now
repeats the request or sends the other item to that printer. Reconciliation
with a different job ID is refused. Recording that the original job printed
closes the queue item without turning the user's report into a printer
receipt; both records survive another restart. Only a new Send now sends the
waiting item, and it uploads without starting a print.

This test makes no physical printer request and does not change the rebuild
gate or Node's production ownership.

```sh
cargo nextest run --locked --manifest-path rust/Cargo.toml -p pp-core \
  --test runtime_m0 -E 'test(send_start_recovery::)'
```

### Upload reply after the dispatch session is revoked (GRE-2033)

The Rust-only server uses two sessions for the same disposable account.
The first dispatches an upload-only item. A loopback Moonraker fake accepts
one upload and holds its successful reply while that session signs out.
The other session remains valid, but the worker cannot use it to confirm
the effect. When the reply arrives, Rust fences the original attempt and
keeps the matching printer receipt as observed evidence, not as success.
The proof starts in server mode because desktop sign-out stops the runtime.

After restart in the Rust-only desktop launcher, the original job still
requires reconciliation. Neither Send now nor Send ready resends or
dispatches the other waiting item.
Reconciliation for another job ID is refused. An explicit report that the
original job printed confirms the existing receipt and records it in the
reconciliation history. Both records survive another restart; the fake
receives no second upload or print-start request.

The proof uses disposable data and no physical printer, and changes
neither Node production ownership nor the rebuild gate.

```sh
cargo nextest run --locked --manifest-path rust/Cargo.toml -p pp-core \
  --test runtime_m0 -E 'test(runtime_preserves_observed_upload_after_dispatch_session_is_revoked)'
```

## Slicer gram estimate (GRE-1238)

`pp_domain::slicer_grams::estimate` reads the estimate from the bytes the worker
already read for the upload, before the upload, and contacts nothing:

- text G-code: within the first and last MiB, `; total filament used [g] =`
  (PrusaSlicer, SuperSlicer), else `; total filament weight [g] :` (OrcaSlicer,
  BambuStudio), else `; filament used [g] =` with one value per extruder summed;
- binary G-code (`.bgcode`): the same keys in the uncompressed print metadata
  block, else the printer metadata block, before the first G-code block.

The length comes from `; total filament length [mm] :` (OrcaSlicer), else
`; filament used [mm] =` summed. Grams over length is the send's grams per
millimetre, which the status watcher multiplies by the length the printer
measures at finish. With several extruders this is one blended factor over
all filaments. A file with grams but no positive length records the
estimate with no factor, so the estimate stays after the print.

A file with no such value, a compressed metadata block, a value that is not a
positive number, or Cura's metres-only comment gives no estimate. The link then
has no grams row, and the printer's measured length at finish is not recorded
either, because there is no grams per millimetre to convert it with. A send without
Checkoff units creates no link and records nothing.

## Tests

```sh
cargo nextest run --locked --manifest-path rust/Cargo.toml -p pp-storage -E 'test(ticket_t_26) | test(remapped_queue_rows_match_literal_node_results)'
cargo nextest run --locked --manifest-path rust/Cargo.toml -p pp-api -p pp-core -E 'test(ticket_t_26) | test(add_to_queue)'
cargo nextest run --locked --manifest-path rust/Cargo.toml -p pp-storage -E 'test(the_form)'
cargo nextest run --locked --manifest-path rust/Cargo.toml -p pp-storage -E 'test(outcome_unknown) | test(farm_lists_skip)'
cargo nextest run --locked --manifest-path rust/Cargo.toml -p pp-core -E 'test(send_queue_rust_only_runtime) | test(client_routes_match_registrations)'
cargo nextest run --locked --manifest-path rust/Cargo.toml -p pp-core -E 'test(gre_1240)'
```

`send_queue_rust_only_runtime_sends_once_and_never_resends_an_unknown_outcome`
runs the Rust-only runtime against three loopback Moonraker simulators: one
accepts the upload (one `POST /server/files/upload`, no start), one closes the
connection without answering (`outcome_unknown`, refused Send now, unchanged
after a restart, no second upload), and one refuses it (`error` with the
printer's reason and no API key). The status watchers poll each simulator
with GETs, so the test counts every other request as a send.

`send_queue_rust_only_runtime_owns_prusalink_uploads_end_to_end` (GRE-1240)
does the same against three loopback PrusaLink simulators with a username and
password (`pp_testkit::prusalink::UploadPrinter`, which keeps each request's
body, so the test checks that every `PUT` arrived whole and carried exactly
the staged file, with exact `print-after-upload` and `overwrite` values).
They answer the probe without a Digest challenge; the driver tests
(`ticket_t_22_upload_puts_the_body_once` and the two `upload_is_not_replayed`
tests) cover the challenge and a 401. A send with Start is one `PUT /api/v1/files/usb/plate.gcode` with
`print-after-upload: ?1` and no other send request; a malformed answer to the
`PUT` is `outcome_unknown`, refused on Send now and after a restart, and never
resent; a refused `PUT` is `error` with the printer's reason. The worker tests
named `gre_1240` cover the same cases without HTTP, plus a 401 refusal, the job
result's `remote_path` (`usb/a.gcode`), the Checkoff link and the deleted
staged directory.
