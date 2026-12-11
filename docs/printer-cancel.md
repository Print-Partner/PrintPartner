# Printer cancel

`POST /api/v2/printers/{id}/cancel` (`cancelPrinterJob` in the generated
client) cancels the print a user sees on a Moonraker or PrusaLink printer
(GRE-1128). The Rust core serves it with no feature or environment gate and
no Node fallback.

`pp_api::printer_cancel` owns the route, `pp_core::printer_cancel` reads
the printer link and calls the driver's `cancel_print` (GRE-2153), and
`pp_storage::jobs` stores the intent and effect (job kind `printer-cancel`,
effect `printer_cancel`).

## Request

`{"expected_filename": "benchy.gcode", "request_id": "3f9c0d2e"}`.
`expected_filename` is the file the user saw printing. `request_id` names one
click, 1 to 64 visible ASCII characters: resending it for the same printer
and file answers the first outcome and sends nothing. Admission is the
accepted gate (loopback Host and Origin, then a session cookie or an API
key); without a credential the answer is 401 and nothing is stored.

## Steps

1. Read the printer's link. A missing printer is 404 `printer_not_found`, an
   unlinked one 409 `printer_not_linked`, and a Bambu or Home Assistant
   printer 409 `cancel_unsupported`: Bambu stays status-only. None of these
   stores a job or opens a connection.
2. Enqueue and claim one `printer-cancel` job and admit its `printer_cancel`
   effect. The driver then sends the cancel once, only while the printer
   prints or pauses the expected file, and never retries. Then:

| Printer answer | Job | HTTP |
| --- | --- | --- |
| Cancel accepted | Effect confirmed, `succeeded` | 200 `outcome: "cancelled"` |
| Another file or none | Effect denied, `failed` | 409 `cancel_job_changed` |
| Not printing or paused | Effect denied, `failed` | 409 `printer_not_printing` |
| Unreachable before sending | Effect denied, `failed` | 503 `printer_offline` |
| Cancel refused (HTTP 400, 401, 403, 404, 409, 422) | Effect denied, `failed` | 502 `cancel_rejected` |
| No answer after sending, or another status | `reconciliation_required` | 200 `outcome: "unknown"` |

A denied effect holds nothing, so the next click asks the printer again. An
unknown outcome holds the printer: every later cancel for it is 409
`cancel_outcome_unknown` and sends nothing until the job is reconciled.

## Answer

`PrinterCancelReceipt` has `job_id`, `outcome`, `filename`, `printed_seconds`
(the printer's reported print time, or null), `affected_units`, `undoable`
(always false) and `detail` (the unknown-outcome text, or null).
`affected_units` lists the Checkoff units still `watching` that file on that
printer. A resent click answers from the stored job with both null.

A cancel never changes Checkoff links, bed-clear state, or the send queue and
its order. A cancelled print reads as needing clearing until the user
confirms the bed ([Farm reads](farm-reads.md)).

## Restart

An attempt interrupted after its effect was admitted becomes
`reconciliation_required` and holds the printer. One interrupted before
then fails unsent and never runs later.

## Not yet built

A reconcile route for an unknown cancel and a farm-log entry (GRE-2224), and the UI.

Tests: `pp-api/tests/printer_cancel_http.rs` and
`pp-core/src/printer_cancel/tests.rs`. No test contacts a real printer.
