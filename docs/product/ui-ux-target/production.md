# Production and sends UI target

[UI and UX target](../ui-ux-target.md) owns the shared design rules.
This page owns this feature's contracts and delivery slices.

## Contracts

Status terms and the Rust-only rule are defined in the [contract overview](../ui-ux-target.md#contracts-the-ui-needs).

| Need | Contract | Status |
| --- | --- | --- |
| Plates workspace, initialize, arrange, edits and restore | `GET /plans/{id}/plates`, `POST /plans/{id}/plates/initialize`, `/arrange`, `/restore`, and the unit routes under `/plans/{id}/plates/{plateId}/units/{token}` (also at `/api/v2`) | Exists in Node; served from Rust (GRE-419); see [Accepted Plate routes in Rust](../../records/d19-publication-client.md#accepted-plate-routes-in-rust-gre-419) |
| Production setup | `GET` and `PATCH /plans/{id}/production-setup` (root only, as in Node) | Exists in Node; served from Rust (GRE-1209); see [Production setup in Rust](../../records/d19-publication-client.md#production-setup-in-rust-gre-1209) |
| Send queue | `GET /api/v2/printer-send-queue`; `POST /api/v2/printer-send-queue` (Add, a `multipart/form-data` upload); `POST .../{id}/dispatch`, `.../drain`, `.../{id}/reconcile`, `DELETE .../{id}` | Exists in Rust behind `desktop_rebuild`: the read (GRE-1125), Add (GRE-1227), and Send now, Send ready, Reconcile and Remove with the upload worker (GRE-365). Add, Send now, Reconcile and Remove are typed routes in the generated client (GRE-1460). Reconcile is on the Production tab's Outcome unknown rows (GRE-1524). See [Send queue](../../send-queue.md) |

## Delivery slices

Numbers preserve the [product build order](../ui-ux-target.md#build-order); Linear owns execution state.

| # | Slice | Usable result |
| --- | --- | --- |
| 10 | Production, send sheet and risk-scaled cancel confirmation | Send and cancel explicitly |

## Production tab (GRE-1486)

`/builds/:id/production` lists this Build's sends: queue items whose `profile_id` is the Build, newest first, without removed ones (but see Row actions). Each row shows the file, the printer, Upload only or Upload and start print, the time, and a state: Not sent (`queued`), Sending, Sent (`done`), Failed with the stored error, or Outcome unknown. While a row is Sending the list reads the queue every 3 seconds. With the Farm Module off the tab shows the Module-off state and no sheet.

### Job & Parts (GRE-2213)

Above the sends, the tab shows this Build's running prints (`watching`) and failed prints (`host_failed`, or a host outcome of `failed`) from `GET /api/v2/printer-checkoff`, failed first. Each card names the plate file, the printer, the status and the unit count, and lists the plate's Parts one line per Part with its units. A failed plate's Parts show without an extra click.

Filament warnings come from the Build's filament shortfalls (`GET /api/v2/plans/{id}/filament-shortfalls`, read only while a card shows) and the printer's `loaded_filaments`:

- **Wrong material or color loaded** when every loaded slot reports a filament and none is the one the plate's Parts need. A slot that reports no filament, or a printer with no slots, makes the answer Unknown, never wrong.
- **Short in Spoolman** when Spoolman's grams are strictly less than the plate needs. The plate's grams are each Part's recorded grams per remaining unit times its units on the plate; with any Part unrecorded they are unknown and no shortfall shows.
- **Loaded spool run-out** reads, for example, `S-11 runs out at 71%` only when the loaded spool's remaining grams and the plate's grams are both known. The core does not report loaded-spool grams yet, so it reads Unknown.
- **Spoolman off** replaces the stock lines and hides Refresh stock. Unreachable Spoolman reads Stock: Unknown with the reason.

A plate's Part list or the Plan's Parts table with more than 120 rows renders only the rows near the viewport against the page's own scroll, with spacer rows for the rest; there is no inner scroll box. A row that held focus stays mounted, so an unsaved edit in it is kept. The Overview's Filament section adds a Loaded fact per filament: the printer and slot holding it, Not loaded with the mismatch, or Unknown.

"Send a file" opens a sheet with the file (`.gcode`, `.gco` or `.bgcode`; anything else is refused before a request), a Moonraker or PrusaLink printer from `GET /api/v2/printers` with its current state, and Upload only or Upload and start print. Upload only is selected each time the sheet opens.

The sheet shows the selected filename beside **Change sliced file**. Canceling the start question keeps that file selected and returns to the sheet. Closing the sheet clears the selection.

- **Checkoff units (GRE-1896):** when a file is chosen, the sheet sends it to the core's preview, `POST /api/v2/printer-send-queue/checkoff-preview`, which reads the file's object names and matches them to this Build's units still to print ([Checkoff units a send links](../../send-queue.md#checkoff-units-a-send-links-gre-1896)). The sheet lists the matched units per Part, for example `bracket.stl × 2`, and the names that matched none. It says the send links no units and records no grams when nothing matches, when the core cannot decode a binary G-code file (`unsupported`) or reads it as damaged (`unreadable`), when the file names more than 10,000 objects or prints more units than one send can link, and when the preview fails. Choosing another file or closing the sheet aborts a preview still running, and Send waits until the preview answers. When the preview succeeded, Add sends `link_checkoff` with the preview's `binding`, and the core links the same units from the bytes it stages. If they changed meanwhile, Add answers 409 `send_units_changed`: nothing is queued, the sheet shows the reason and reads the preview again, and the next Send carries the new binding. After a failed preview Add sends no `link_checkoff`. The preview queues nothing and sends nothing to a printer.
- **Upload only:** Send runs Add with `start` and `wait_for_idle` off, then Send now.
- **Upload and start print:** offered only when the printer's execution state is idle (Ready, or Bed to clear after a finished print), which is what the route accepts for a start. Otherwise it is disabled and says why. Send opens a confirmation naming the file and the printer, whose first line says when the bed needs clearing. Only its Start print runs Add with `start` and `wait_for_idle` on, then Send now.

Cancel, Close, Escape, a click beside the sheet, a swipe down, or leaving this tab or the Build before Add answers cancels the Send: Send now is never sent, and the file stays in the queue as Not sent (GRE-2556). The tab says so, or why Add refused the file, and names the file. It stops saying it once a later action on the file in the queue made it untrue. The sheet says how far the Send is. Once Send now is out it offers no Cancel, and Close only closes it.

Send now names the printer that the row or the confirmation showed, and the core refuses it with nothing sent when the file has moved to another one (GRE-2551). A confirmation closes and says so when its file moves or can no longer be sent. A press, a double click or a focus from before the move does nothing for the new printer.

A confirmed start also names the connection that the printer had when the confirmation opened, and the core refuses it with nothing sent when the printer's connection leads to another machine by then (GRE-2554). Pressing Send now again asks about the new one. When a row's printer cannot be read, Send now asks nothing, sends nothing and says so.

The UI never sends `force`. Nothing is sent when the tab or sheet opens, when a file is chosen, on reload or on reconnect. A refusal from Send now leaves a Not sent row and shows the core's reason. A lost answer, or a 5xx from Add or Send now (the write may have committed), re-reads the queue and repeats nothing.
`Production and Send help` under the Build tabs discloses these rules and `Outcome unknown` reconciliation inline from `workflowHelp.ts`.

## Bambu Connect (GRE-1994)

On local Rust desktop, a Build with Bambu enabled has a separate **Bambu Connect**
section. Choose a sliced file and press **Stage file**. Only after staging succeeds
does **Open in Bambu Connect** appear. Opening hands the staged file to Connect;
choose the printer and press **Send** there. Choosing a new file clears the previous
Open action. Print Partner never retries staging or opening on its own, writes to the
send queue, changes Checkoff, or contacts a printer. Bambu LAN stays status-only.

## Row actions (GRE-1524)

Each send row offers actions for its state. Only Send now on an Upload and start print row asks first; every other action writes on one press.

| Row state | Actions |
| --- | --- |
| Not sent | Send now, Remove |
| Failed | Send now, Remove |
| Outcome unknown | It printed, It did not print, Remove (no Send now) |
| Sending, Sent, Removed, No longer listed | None |

- **Send now** on an Upload and start print row reads the printers again, then opens the same "Start this print?" confirmation as the sheet, with the bed warning first when the printer now shows Bed to clear. When the printer's state cannot be read, the confirmation says so and asks to check the bed. On an Upload only row it sends at once. The confirmation closes by itself when the file moves to another printer, is sent or is removed in another window, and the row says which, with keyboard focus on it. A removed file's row stays for that, as Removed, until the user's next action on a row, or until the tab is left (GRE-2558). A full queue can drop a file at once when it is removed or sent. The page can't tell which, so that row says No longer listed, with the printer and time last read. One already read as Sent or Removed keeps that state.
- **It printed** and **It did not print** are separate, explicitly labelled buttons. Neither is styled or focused as the default, so a mis-tap or Enter never records an answer. Each sends Reconcile with `{printed, job_id}`, where `job_id` is the row's `upload_job_id`. It printed makes the row Sent; It did not print makes it Failed, and Send now sends it again only when pressed.
- **Answers from the core:** a 4xx, including 409 `send_changed` for an answer about an earlier send, re-reads the queue and shows the problem's detail on the row. A 5xx or no answer re-reads and says Print Partner could not confirm what the core did. Nothing is repeated on its own.
- **One write at a time:** a row's buttons are off, and say so, from the press until the queue has been read again. Offline, they say why. A row's last notice stays until its next action, so a refusal's reason is still shown after the re-read changes the row.

## Managed Plates and local slicer handoff (GRE-1990)

In `/builds/:id/production`, the **Managed Plates** section reads `GET /api/v2/plans/{id}/plates`
and shows empty-plan, setup, unplaced-unit, loading, error, and ready states. Each ready Plate
renders an inline SVG bed preview (`PlatePreview.tsx`, GRE-1112) showing the bed grid, printable
margin, and placed unit footprints with a structured text equivalent (bed size in mm, each unit's
name, dimensions, coordinates, and pinned or printed state). The preview uses no `<canvas>` or
WebGL and renders cleanly with WebGL forced off; `web/apps/ui/test/bundle.test.ts` checks that
Three.js is absent from `@print-partner/ui`'s initial import graph, and
`web/apps/ui/test/browser/plate-preview.browser.mjs` verifies the preview in Chromium and
WebKitGTK with WebGL disabled. For a ready Plate revision, **Download managed 3MF** (`GET
/api/v2/plans/{id}/exports/managed-3mf?plate_revision_id=`) stays available regardless of local
slicer availability.

### Prepare Plates (GRE-2372)

An accepted Plan has no Plates until someone prepares them, and an Accept that changes its units
clears the ones it had. The section then says how many units are left to print and offers
**Prepare Plates**. Without a printer that has a bed width, depth and height it links to Printers
in Settings instead, and with every unit printed it says there is nothing to lay out. The STL
pack, the checklist and Checkoff never need Plates.

The form lists the units still to print by Part, with the numbers Checkoff shows, for example
`bracket.stl` "units 4 and 5 of 5". Printed units stay printed and are not offered. Each Part, each
unit, or everything the filter matches takes a printer or **Not on a Plate**. The only printer is
chosen from the start. **Review** then lists the units by printer and the ones left off, and only
its **Prepare Plates** button writes: one `POST /api/v2/plans/{id}/plates/initialize` with the
Plan, Plate revision and unit IDs the form showed. The core arranges the units and picks the number
of Plates. Nothing is sliced, queued or sent, and Cancel stores nothing.

- **Something changed.** The form reads the Plates again when it opens, just before it writes and
  after any answer but a success. When the Plan, its units or the printers differ from what it
  showed, it writes nothing, says what changed, keeps the choices that still apply and goes back to
  the first step. The core itself refuses only another Plan or Plate revision, not a unit printed or
  a printer changed meanwhile.
- **A refusal** names the unit and the printer when the core does, for example a unit too large for
  the bed.
- **A lost answer** or a 5xx is never sent again by itself. If the core then has Plates, the section
  shows them and says so. If not, another try is safe, because the core answers a repeat with the
  Plates it already made.
- **Closing the form** while it is saving does not stop the write. The section shows the result.

A ready layout says how many units its managed 3MF holds and how many of those are already printed,
that **Remaining units only** changes the STL pack and not this file, and how many units of the Plan
are on no Plate. Units left off, manual positions and a new layout over an existing one are not
offered here.

When `GET /api/v2/slicer-instances` is mounted (local Rust desktop), the section shows the
local slicer picker and an explicit **Send Plate N to slicer** button per Plate (`POST
/api/v2/plans/{id}/exports/slicer-handoff`). If `default_instance_id` is `null` or a
previously selected instance becomes unavailable, the UI keeps the selection empty and states
why without silently switching to another slicer. On headless servers or shared listeners
(`404` or `403`), the section explains that local slicer handoff is desktop-only while
keeping managed 3MF download available.

## Downloads (GRE-1534, GRE-426 part 1)

At the top of the Production tab, above the sends: **Download STL pack**, with **Remaining units only**, and **Download checklist**. They call `GET /api/v2/plans/{id}/exports/stl-pack` (`?scope=remaining` when ticked) and `GET /api/v2/plans/{id}/exports/checklist`. Both answer a file, so neither is in the generated client.

Each download takes two steps, so the page never holds the file:

1. The UI requests the route with `fetchCore` and an `AbortController`. A refusal is shown under the action and nothing is saved; a 401 opens sign-in, as any read does. On success the UI aborts the request without reading the body.
2. The UI starts a browser download of the same path with an anchor and `download`. The session cookie authenticates the same-origin GET, and the browser saves the file under the server's name (`<build-slug>-vN-stl.zip`, `<build-slug>-vN-checklist.html`) with its own progress.

The action reads "Preparing download" until step 1 answers, and can be used again after a refusal. A refusal shows the problem's `detail`. For `source_files_unavailable` it also lists each file from the problem's `files` member (`CoreError.files`) as "Source: path reason", with the reason in words; an unknown reason reads "is unavailable". Under the STL pack action: "If the download fails part-way, a Source file changed while it was being packed. Download again." A Build with no accepted Plan shows one line instead of the actions.

The core builds the file twice for one download, once for the check and once for the browser. GRE-426 accepts that cost, and its PR 2 measures it.
