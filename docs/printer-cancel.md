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
| Cancel refused | effect denied, `failed` | 502 `cancel_rejected` |
| No answer after sending | `reconciliation_required` | 200 `outcome: "unknown"` |

An unknown outcome holds the printer, also across a restart: later clicks are
409 `cancel_outcome_unknown` and send nothing. A cancel still running on the
printer makes a click 409 `cancel_in_progress`; full worker admission makes it
503 `cancel_busy`. Neither sends, and a new click may succeed. An attempt
interrupted before its effect fails unsent.

The receipt has `printed_seconds`, `affected_units` (Checkoff units still
`watching` that file there) and `undoable: false`. A cancel never changes
Checkoff links, bed-clear state ([Farm reads](farm-reads.md)) or the send
queue. Not yet built: reconcile route and farm-log entry (GRE-2224), and UI.
