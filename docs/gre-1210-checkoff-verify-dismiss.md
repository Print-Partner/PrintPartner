# Single-link Checkoff verify and dismiss (GRE-1210)

> **Retired gates:** RET-04 removed the `desktop_rebuild` Cargo feature and the `PP_DESKTOP_REBUILD` switch (GRE-2204, GRE-2209, GRE-2219). This page records the slice as it shipped. Every `desktop_rebuild` or `PP_DESKTOP_REBUILD` condition below now always holds, and the flag-off behavior it describes no longer exists.

Rust serves Node's `POST /printer-checkoff/verify` and
`POST /printer-checkoff/dismiss`. Both mount on `/`, `/api/v1` and `/api/v2`
inside `pp_api::checkoff::checkoff_router`, so they exist only when
`PP_DESKTOP_REBUILD` is `1` or `true`. They use the same admission gate as the
other Checkoff routes: loopback, exact Host and Origin, and a session or API
key. There is no fallback to Node.

## Requests

| Route | Body | Success | Refusals |
| --- | --- | --- | --- |
| `POST /printer-checkoff/verify` | `link_id`, `decisions`, optional `additional_decisions` | 200 `{ link, units_confirmed, units_rejected, outcomes }` | 400 invalid body, missing `link_id`, decision or left-fill errors; 404 unknown link; 409 link not `awaiting_verify`, or link no longer maps to the Accepted Plan; 500/503 as other Checkoff writes |
| `POST /printer-checkoff/dismiss` | `link_id` | 200 `{ link }` with state `dismissed` | 400 missing `link_id`; 404 unknown link; 409 link not `host_failed` |

## One transaction

A verify that returns 200 commits all of this together. A refusal or a failure
in any step rolls all of it back.

1. The confirmed units become printed, the link and its print outcomes are
   written (existing `verify::verify`).
2. **Spoolman deduction intent.** `spoolman_deductions::record_link` records
   the confirmed units through the same code as a verify burst
   (`record_burst`), under its own `ppv_` token. It runs only when
   `units_confirmed > 0`. Units already in `spoolman_deduction_units` are
   skipped, so a repeat or a stale host file never deducts twice. The Module
   setting, link grams, pinned spool and integration state give the same
   `pending` or `skipped` rows as a burst.
3. **Notifications.** `notifications::enqueue_in_tx` inserts `print.verified`
   (when `units_confirmed > 0`) and `print.rejected` (when
   `units_rejected > 0`) deliveries for every matching target. The payload is
   Node's: `link_id`, `profile_id`, `filename`, `integration_id` and
   `units_confirmed` or `units_rejected`. The event key is
   `<event>:<link_id>:<resolved unit + extra count>`, so each verify of a link has its
   own key and a replay inserts nothing. Nothing is sent inside the
   transaction. A stored webhook row that does not parse is skipped instead of
   failing the verify.
4. **Unattributed prints.** `unattributed::claim_matching` stamps every open
   print whose `integration_id` equals the link's and whose normalized
   filename equals the link's with `claimed_at` and `claimed_profile_id`. It
   uses the same open-print rule as the Claim route. Like Node's
   `claimMatchingUnattributedPrints`, it adds no link, binding or event.

## Wakes

After a committed single-link verify the writer wakes the deduction worker and
the notification worker. The existing wake after a committed verify burst is
unchanged. The writer thread does no network or Spoolman call; the workers send
after the commit.

## Differences from Node

- Node dispatches webhooks and deducts Spoolman stock after the response, best
  effort, so a crash can lose them. Rust records the intent in the verify's
  transaction and the workers deliver it, with reconcile for unknown results.
- A refused multi-Part verify writes nothing (see `verify.rs`).

## Tests

- `rust/crates/pp-storage/tests/checkoff_verification.rs`: deduction rows,
  delivery rows and keys, claimed prints and wake counts across partial,
  repeated and stale verifies; rollback when a notification insert fails; the
  Module-off and missing-integration cases.
- `rust/crates/pp-api/tests/checkoff_single_http.rs`: dismiss and verify on all
  three aliases, 401 without a session, 400/404/409 refusals, and 404 when the
  flag is off.
