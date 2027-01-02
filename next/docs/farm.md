# Daily work and Farm

## Start with Today

Each active build appears once. Today puts inspections and reprints first, followed by plan decisions, other work and holds. Within each group, earlier due dates come first. Orders is optional. Switching it off hides customer fields and ignores order holds without erasing the order.

Builds, Today, Overview and the assistant's `list_plans` use the same next step. Check batch counts distinct unverified copies across batches. Finish checklist opens Notes when the last fitted piece still leaves workshop tasks. Complete builds remain in Builds and History.

Review finished prints individually or in a group. A grouped inspection starts with distinct exact matches checked. Uncheck anything you have not examined. A printer status, a snapshot and a clear bed each tell you something different. Only an explicit inspection can mark a copy good.

## Hand off a sliced file

Choose **Production → Add to queue**. Moonraker and PrusaLink offer upload only or an explicit start. For Bambu LAN, Home Assistant and manual profiles, choose **Download file** on the queued entry. Check the file, printer and bed before using the printer’s own controls. A download leaves the item queued. Remove it once you have handed it off. Use **Outside print** to record work if the printer does not report it.

Switching the destination in the file picker to a manual profile clears any start choice. Returning to an upload-capable profile defaults to upload only. The host also clears start requests on new manual entries. Moving an existing queue entry preserves its original intent. Check that choice again if you move it back to an upload-capable printer. Only a fresh confirmation can start a job.

If a Prusa reports a job but its details are missing, wait for a complete reading before confirming bed clearance. An omitted Bambu HMS field leaves the last known warning in place.

## Arrange the workshop

Use [discovery](discovery.md) or add manual profiles. In **Farm → Room layout**, use the pencil to name a room. Drag a printer onto a shelf in that room, or select **Move** and choose a position by keyboard or touch. An occupied position swaps the printers. Changing rooms leaves the printer unplaced in its new room. This changes neither the queue nor its destinations.

Each room supports 100 shelves with three positions each. The layout belongs to the single workshop owner. Paired viewers can read it. Slot labels show the assigned spool, with live AMS readings separate when available.

## Track service

Open **Service → Add reminder**. Give the task a name and a print-hour interval. Add days for a calendar deadline. The workshop host’s calendar determines the date. A task stays due throughout that day and becomes overdue the following day. The first limit reached triggers the reminder. **Mark done** records the date, optional parts and note, then resets only that task. **Stop reminder** keeps past records. **Record service** logs a separate job with an optional next date. A routine task does not clear this date. Use **Edit printer** to explicitly take a machine out of routing for maintenance.

Room positions, reminders and service records travel with a full backup. Observation history, elapsed print counters, camera addresses and credentials stay on their host. A restore carries calendar deadlines, but the new host can count only printing it observes. Review the machine's actual service history after a transfer or extended outage.

## Read the activity report

Choose **Farm → Activity report** for the last 24 hours, seven days or 30 days. Sort by a column heading and use **Export CSV** for exact seconds, UTC window boundaries and percentages.

- Coverage is observed time divided by the selected window. Utilization is printing time divided by observed time. For example, eight printing hours in sixteen observed hours means 50% utilization and 66.7% coverage for a day.
- Ready time requires an idle state and a confirmed clear bed. An unchecked bed counts separately. The longest ready interval is clipped to the selected window.
- Only intervals between valid readings at most 90 seconds apart in one host session count. Gaps, restarts and time outside retained history are unknown. Each printer retains up to 16,384 compressed intervals. A system clock moving backward cannot count a second twice.
- A queued match requires a recent reading, an enabled upload-capable driver, a clear bed, compatible hardware, linked copies and known matching stock. Check the whole schedule for competing demand. The report does not move or dispatch a file.
- After a failed Spoolman refresh, a disconnect, an incoming inventory transfer or a usage attempt, saved balances remain visible in Stock as historical readings. Open windows update when the reading changes. A window with an active edit prompts you to review the saved copy. Refresh inventory on this host to use the weights for planning. Unknown stock and an empty spool are different.

## Review alerts and cameras

**Activity** lists local alerts and quiet hours. The monitor reads Bambu HMS and print error codes from LAN status reports, Moonraker print statistics and PrusaLink printer and job states. The same active condition raises one alert. Loss of contact cannot clear it. A missing Bambu code field leaves the corresponding fault active. If PrusaLink cannot return job details, the app waits for a reliable reading before offering bed clearance or a finished print for review. Disabling or replacing a connection keeps the history and ends tracking without reporting a recovery. Known diagnostic text and bounded codes replace arbitrary driver messages. The lookup table is deliberately small. Consult the printer display for unfamiliar codes.

Desktop alerts require permission and an open app window. Clicking an alert brings the app forward and opens Today if no dialog or save is active. Optional Discord and local webhook delivery use the existing event preferences. Recovery stays in the local log and desktop alerts. Only new incidents and bed checks trigger the optional attention webhook. Webhook payloads exclude customer data, filenames and device addresses. Check **Delivery log** after a lost reply.

For a private camera, set a snapshot URL in **Activity** and enable Farm. Use a trusted local JPEG or PNG endpoint without credentials, query parameters or fragments. In **Cameras**, select **Start cameras**. Up to three requests run together. The next cycle begins ten seconds after the last one finishes. Select a frame to enlarge it. **Stop cameras**, hiding the page or navigating away releases the frames. After reconnecting, start the cameras again when needed. The console does not record video. Only owners can request images.
