# Printer cancel

`POST /api/v2/printers/{id}/cancel` (`cancelPrinterJob`) cancels the print a
user sees on a Moonraker or PrusaLink printer (GRE-1128), with no gate or Node
fallback. `pp_api::printer_cancel` owns the route, `pp_core::printer_cancel`
calls the driver's `cancel_print`, and `pp_storage::jobs` stores the
`printer-cancel` job and its `printer_cancel` effect.

The body is `{"expected_filename", "request_id"}`. A resent `request_id` for
the same printer and file answers from the stored job and sends nothing.

The credential is proven against storage first: a missing, revoked or unknown
one is 401 before the body or the printer is read, and nothing is stored.
Then a missing printer is 404 `printer_not_found`, an unlinked one 409
`printer_not_linked`, and Bambu or Home Assistant 409 `cancel_unsupported`,
with no job and no connection.

Otherwise one job is claimed and its effect admitted, and the driver sends
once, only while the printer prints or pauses the expected file:

| Printer answer | Job | HTTP |
| --- | --- | --- |
| Cancel accepted | `succeeded` | 200 `outcome: "cancelled"` |
| Another file, not printing, unreachable | effect denied, `failed` | 409 `cancel_job_changed`, 409 `printer_not_printing`, 503 `printer_offline` |
| Cancel refused | effect denied (`effect_rejected`), `failed` | 502 `cancel_rejected` |
| No answer after sending | `reconciliation_required`, with the driver's account in `recovery` | 200 `outcome: "unknown"` |

A resent click answers from the job: `succeeded` is 200 `cancelled`, a cancel
the printer refused is 502 `cancel_rejected`, any other failed or closed job is
409 `cancel_not_sent`, and an unresolved one is 200 `unknown`.

An unknown outcome holds the printer, also across a restart: later clicks are
409 `cancel_outcome_unknown` and send nothing. A cancel still running on the
printer makes a click 409 `cancel_in_progress`; full worker admission makes it
503 `cancel_busy`. Neither sends, and a new click may succeed. An attempt
interrupted before its effect fails unsent.

The receipt has `printed_seconds`, `affected_units` (Checkoff units still
`watching` that file there) and `undoable: false`. A cancel never changes
Checkoff links, bed-clear state ([Farm reads](farm-reads.md)) or the send
queue.

## Reconcile an unknown cancel

`POST /api/v2/printers/{id}/cancel/reconcile` (`reconcilePrinterCancel`,
GRE-2224) takes `{"job_id", "cancelled"}` after the user checks the printer.
The credential is proven first, as above. `cancelled: true` confirms the
effect and the job succeeds (200 `outcome: "cancelled"`); `false` records no
effect and the job fails (200 `outcome: "not_cancelled"`). Either frees the
printer for the next cancel, and nothing is sent. A job that is not this
printer's cancel is 404 `cancel_not_found`; one whose outcome is not unknown is
409 `cancel_not_unknown`.

## Farm log

Each confirmed cancel, unknown cancel, and unknown cancel reconciled as not
cancelled is a `printer_cancel` entry in the [Farm log](farm-log.md), read
from its job, so it survives restart. It never offers undo
(`printer_command`). Refusals sent nothing and are not logged. The UI does
not show cancel yet.
