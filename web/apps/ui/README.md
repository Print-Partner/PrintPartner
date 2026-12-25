# @print-partner/ui

The replacement Print Partner UI. It talks only to the Rust core. The design it
builds toward is [UI and UX target](../../../docs/product/ui-ux-target.md);
[ADR 0008](../../../docs/adr/0008-replace-the-old-screens.md) says why it is a new
package instead of a port of `apps/web`.

Today it has the app frame (rail, live pulse line, command palette, shortcut
list), the shared five-state screen template, the read-only Builds list and Build
Overview, the Farm printer list, an empty screen for each other destination, a
type specimen at `/type`, the screen states on sample data at `/states/:kind`,
every printer status at `/states/printers`, and a Not found route. Other product
data screens arrive in their own slices.

## Commands

Run from the repository root after `npm --prefix web ci`:

```sh
npm --prefix web run dev --workspace @print-partner/ui
npm --prefix web run build --workspace @print-partner/ui
npm --prefix web run typecheck --workspace @print-partner/ui
npm --prefix web run lint --workspace @print-partner/ui
npm --prefix web run test --workspace @print-partner/ui
```

`just ci --only ui-package` runs typecheck, lint, test, build and the
`test:browser` font request check. The legacy root
`build`, `typecheck` and `test` scripts do not include this package.

## App frame

`src/frame/destinations.ts` lists the five destinations once; the rail, the
shortcuts, the palette and the shortcut list read it. `/` redirects to `/today`.

- `G` then `T`, `B`, `F`, `L` or `,` within 1.5 s goes to a destination, and `?`
  opens the shortcut list; both are ignored in text fields and behind a dialog.
  `Cmd/Ctrl+K` toggles the palette from anywhere (`src/frame/useShortcuts.ts`).
- Single-key shortcuts (the `G` sequences and `?`) can be turned off, as WCAG
  2.1.4 requires: a checkbox in the shortcut list and a palette command. The
  choice is saved in `localStorage` (`pp.characterShortcuts`); if storage throws,
  they stay on. `Cmd/Ctrl+K` always works.
- Dialogs use Radix Dialog and the palette uses cmdk, as `docs/architecture.md`
  asks. Import Radix Dialog from `src/frame/radixDialog.tsx`, which keeps the press
  that opens or closes a dialog from acting on the other side of it; ESLint refuses
  the package itself. A dialog that puts another button in a button's place while
  it is open calls `endPress` from `src/frame/press.ts`. So does a list row whose
  buttons an answer moves; it passes itself, and only a press that began in it ends. A button that
  stops something on its way, such as Cancel while a file is being added to the send queue, takes
  `STOPS` from that file. A press on it works whatever was there before, and also while another
  finger is down, of which a browser makes no click, unless the finger slides off it before it is let
  go. `DetailSheet` puts it on Close and the
  backdrop when it gets `stops`. While a print's button is still being held, a second finger anywhere
  else ends that hold, also when its own press is refused as a double tap. The second
  press of a double click then does nothing anywhere on the control that the first one was on, or
  just beside it, where a phone still hands a tap to that control. On
  every screen, a tap that began on one button never presses another that took its place, and when a
  pressed button has moved or gone, a second press there within 800 ms does nothing. Nor does the
  second of two taps on text, such as a file's name, press a button that came there in between,
  unless the user scrolled with a wheel or a finger. A button also
  moves when the page gets too short to stay where it was scrolled, as when a list gets shorter, and
  when anything but a wheel or a finger scrolls it during a press, but not when the user scrolls. That does not hold for a link outside a dialog, which opens another page. A browser presses a button
  when Space is let go, so that file also refuses a Space that went down before
  `endPress`. A press by Space, mouse or touch that went down on a button that was
  off (`aria-disabled`) does nothing if the button is on by the time it is let go;
  if it is still off, the press can still say why. Type to filter, Up and Down,
  Enter, Escape; keys that belong to an IME composition are left alone.
  Focus stays in the dialog and returns to the element that opened it.
- The "Printer pulse" header region counts printers by state from
  `/ws/printers`; see [Farm and the pulse line](#farm-and-the-pulse-line).
- `src/frame/connection.tsx` polls `GET /health` every 30 s, or 5 s while it
  fails, and shares `checking`, `online` or `offline`. Each probe gives up after
  4 s. The core alone decides: reads and changes also run while the browser
  reports no network (`createQueryClient` in `src/App.tsx`), since the core can
  be on the same computer. A change that cannot reach the core fails, after its
  own retries; it is never held for the network. Those retries run a second or two
  after each other, also while the window is hidden, and none goes more than 30 s
  after the first try, as when the computer slept (`retryOnTime`). So nothing goes
  out because the user came back to the window. Reads run again on reconnect, except on
  Board and account setup, where a refused read would drop typed text. An action that
  could publish or replace the draft (Restore as draft, Apply) is off, with the
  reason, while a Plan save is running (`usePlanSaving` in `src/core/planSaves.ts`).

Every screen renders through `ScreenTemplate` (`src/screen/ScreenTemplate.tsx`).
Loading reserves its
rows and shows skeletons after 150 ms with no numbers; error keeps last-known
data with its time and a Retry; module off links to Settings; offline keeps
loaded data and says changes are off. `MutationButton` is the button for any
change: offline it keeps focus, does nothing, and shows the reason beside it as
its `aria-describedby`. `/states/<kind>` renders each state on sample data; any
other kind is Not found.

`test/browser/frame.browser.mjs`, part of `npm run test:browser`, runs axe at
WCAG 2.2 AA in WebKitGTK on every frame page, state and dialog in all three
themes, and fails on sideways scrolling at 200% text and 400% zoom. With
`PP_UI_EVIDENCE_DIR=<dir>` it saves a screenshot of each load there. Its themes
come from `THEMES` in `src/theme/tokenGate.ts`. `test/browser/harness.mjs` holds
the loopback server and WebKitGTK launcher that the browser checks use.

`test/browser/csp.browser.mjs` loads the build under the Rust-only gateway's
Content-Security-Policy in Chromium and WebKitGTK and checks that the UI, the
printer stream and the palette work while planted scripts and an external fetch are
blocked. `src/csp.ts`, imported first by `src/main.tsx`, makes the bundle fit that
policy; see [Content security policy](../../../docs/network-sharing.md#content-security-policy).

## Talking to the Rust core

- The dev server listens on `127.0.0.1:5174` and forwards `/api`, `/ws`,
  `/health` and `/auth` to `PP_UI_CORE_URL`, for example
  `PP_UI_CORE_URL=http://127.0.0.1:8080`. The value must be an http(s) origin
  with no path. There is no default: without it the dev server forwards nothing,
  so it cannot reach the Node server by accident. `core-proxy.ts` holds this
  logic and `test/core-proxy.test.ts` tests it.
- UI code calls the core through `fetchCore` in `src/core/client.ts`. It accepts
  same-origin paths only and sends same-origin credentials. In the desktop app
  and Docker the Rust core serves this UI, so the paths reach it directly. An
  error answer names the core's problem `detail` when it sends one.
- `readCore` and `writeCore` in `src/core/rust.ts` are the typed GET and write.
  `writeCore` checks the body against the generated request schema before it
  sends, and the answer against the response schema.
- When a write is answered, or its answer is lost, a read that is still under way
  can tell what the core held before it. So the page reads that again
  (`src/core/reread.ts`): a screen's first read is ended and started again, and a
  refresh goes on and is followed by one more. A first read is started again only once
  while writes follow each other, as when many matches are applied; after that it counts as
  a refresh. (A first read that waits for the network starts this count again.) `rereadBuild`, for
  a write to a Build's Plan, does the same by itself, because a screen can also learn of a write
  from a read: the Accept gate's preview, or the read before a Restore, can tell that the draft
  was accepted elsewhere. A read that no screen shows any more finishes, and counts
  as out of date. A write itself needs to name only the finished reads it puts out of
  date. A POST that only asks, such as the Send sheet's preview of units, passes
  `asks` to `fetchCore` and has `ASKS` as its query's `meta`. The check of a
  printer's address is one too (`ONLY_ASK` in `src/core/rust.ts`), and the
  connection check has `ASKS`, so that a write does not start its timeout again. Nothing is
  read again once the session has ended.

## Sign-in, setup and recovery

`/login` and `/setup` render outside the frame (`src/auth/`). Both read
`GET /auth/status` first, which reports first-run state and whether this installation can send reset email.

- **First run.** The bootstrap link (`pp-server bootstrap-url`, or the desktop
  app) opens the UI. With no account, the setup screen takes an email and the
  password twice, calls `/auth/register` and opens Today.
- **Sign-in.** Email and password go to `/auth/login`, then the app opens the page
  in `next`. `next` is used only when it is a same-origin path to a screen this UI
  routes (`src/auth/next.ts`); `//host`, full URLs and unknown paths open Today.
  `/Settings/` opens `/settings`, since the core serves only the exact path.
  The gateway fills `next` in when a signed-out browser on the network asks for a page.
  The email is never filled in from the core.
- **Password recovery.** The request screen sends an email address to the Rust
  auth routes only when reset mail is configured. It shows the same confirmation
  for every address and never displays a reset link from the response. Opening a
  reset link replaces the URL to remove the token. A successful reset uses the
  new session and opens Today; an invalid or expired link offers a fresh request.
- **Signed out.** A 401 opens `/login?next=<this page>` (`App.tsx`), from any read
  or write, because `fetchCore` reports each one. On the sign-in and pairing screens a refused password
  or code is only that. A page the user has typed on stays open instead, and says "You were
  signed out. Copy any text you have not saved before you sign in. What this page shows may be out of
  date, so after you sign in, check your last change before you repeat it."
  (`src/frame/SignedOutBanner.tsx`). So does one with a write that holds an edit
  only on screen, marked `meta: KEEP_EDITS` (the Plan's header save and
  autosave), or a Plan that waits for a refresh from Sources; its save status then says "You were signed out,
  and this change may not be saved. Copy it before you sign in."
  (`src/auth/SignedOutNote.tsx`).
  So does any page while a Plan has an edit that is not saved (`src/builds/unsavedEdits.tsx`). The note
  names those that no field on screen shows, under the Build they belong to, as they go when the app
  is loaded afresh. It drops one whose save is confirmed after all.
  From then on it is only to copy from. Printer status stops at the last reading; a file's
  preview image can still load. A write whose answer was lost before that still says so, also when
  the user leaves its field or presses Create again. The page
  stays open even when that text is saved by now: a wrong guess would lose text
  (`src/frame/typedText.ts`). Search boxes and passwords do not count.

  Once a session ends, by a 401, by **Sign out**, by revoking this device or by a restore that is
  done or may be, this load of the app sends nothing more
  (`endRequests` in `src/core/client.ts`) and starts no download, also after signing in again,
  here or in another tab: the new session can be on other data, such as a restored backup. Only
  `/health` and what the sign-in screens use still go out. Signing in, Back, or leaving a kept
  page loads the app afresh (`src/frame/leave.ts`), so a save, a retry or a timer from before is
  never sent. A restore that settles after the user left Settings is named on the page they are on,
  on every sign-in screen too, until the app is loaded afresh. An accepted password or code ends
  this load as well (`src/auth/openApp.ts`), since a retry from before can wait without any 401.
  A 401 to a write that was sent is a lost answer, never proof that it did not land
  (`lostSend` in `src/core/writes.ts`), and it is not sent again. What this page held back says
  "You were signed out, so this try was not sent." A message that names a next step shows `NextStep`
  (`src/frame/SignedOutBanner.tsx`), as a kept page can neither read nor send again. It is a
  component, because the session can end after the message is shown.
  A restore of a snapshot or a Checkoff burst that may have landed then asks the user to look at
  the Plan or the units after signing in: the key that makes a repeat safe goes with this load.
  Provisional.
  If `/auth/status` itself answers
  401, the browser's link to the core has ended, and the screen asks for a new
  sign-in link.
- **Messages.** A wrong email or password, 20 attempts in a minute (429), and an
  unreachable core each have their own text, with no account detail. An
  unreachable core offers Try again.
- **Sign out** in the header and **Revoke this device** in Settings list unsaved Plan edits by
  Build before asking for confirmation. A pending save stays on the list even if the user types
  its value again. Cancel keeps the edits. Plan fields are read-only while either request is in
  flight. Sign out calls `/auth/logout`, drops cached reads and
  replaces the page with `/login`; Back loads the page before afresh, which asks for sign-in
  again. If sign-out
  does not finish, the header says so and the page stays. Writes wait for the answer to a sign-out,
  and to revoking this device (`endSession` in `src/core/client.ts`). After 15 seconds the page
  aborts the request so a late logout response cannot clear a newer sign-in. If the answer is
  lost, cut off or a 5xx, the session may have ended and the user can sign in from another tab. The page
  then sends no write until it is loaded afresh, says so, and still offers the sign-out again; going
  to another page loads that afresh. A refusal of that second sign-out does not end the doubt. Reads,
  and requests that change nothing such as the send preview, go on, so a 401 to one opens sign-in as
  always.

## Builds

`/builds` lists every Build `GET /api/v2/plans` returns, in the core's order,
with its name, a thumbnail of its first Source's first STL, order number,
accepted progress and next action (`src/builds/BuildsList.tsx`). The thumbnail
uses the same `GET /api/v1/sources/{id}/thumbnail?path=` route as Library, at
the row height. The row reads `listBuildLayers` and that Source's file list
only once the row is in the viewport; a failed image says "No preview". The
PNG is not tinted. `/builds/:id` opens the Build workspace: the tab
bar Overview, Sources, Plan, Production, Checkoff, Machine and History, with
Overview at the index route (`src/builds/BuildWorkspace.tsx`).
Overview reads `GET /api/v2/plans/{id}`, `/layers` and `/workflow` and shows
progress, part count, the Plan's freshness with its reasons in words, the next
action with its reason, the count of open decisions, the order number and customer
request, last use, and the layers in layer order. Checkoff is described below.
A request belongs to the Build, draft and screen it was pressed in. The Accept
gate stays with the draft it was opened for: every try of an Accept sends that
draft, its preview and the same key, and if another draft takes its place the
gate says so and sends nothing for the new one. Accept, Restore as draft and the
match of printed units are not sent again once the user has left or cancelled
(`src/core/whileHere.ts`). An Accept with no answer after a minute says that the
outcome is unknown, and still takes the answer. After that, or when the answer
was lost, the next Accept sends that same request again, so it cannot publish
changes made since. It gives up the first one with its retries, so nothing goes
out by itself after a refusal. A gate that is closed and opened again keeps to this: during
that minute it sends nothing and says so. When the core says that the draft was
already accepted, the gate says that it was, and reads the Plan again. While the
preview has failed, the gate asks to check that again first.

A Plan edit that is not saved is named until the user saves it or lets it go
(`src/builds/unsavedEdits.tsx`). The Accept gate lists such edits, and Accept and
Stage for Apply stay off until the user chooses to go on without them. After an
Accept, a refresh from Sources or a visit elsewhere, the fields show what the core
saved, and the Plan tab lists the edits it did not. A value that another window
has saved is not listed. Accept waits until the Plan and the preview are of the
same draft revision, so the list is right for what it publishes. If the Plan
cannot be read, the gate says so and offers to check again. The list is kept in
memory only, so a reload drops it.

Leaving a field saves only what was typed in it since the last try. After a failed
save the field keeps the typed value, and only typing in it again, or Enter in it,
sends that value. The status line names such edits, also after a later save of
another field went through or was refused too. It keeps apart those that the core
refused and those that it never confirmed. When a save fails, those that waited
behind it are not sent. When the last save was refused because the session had
ended, it asks to sign in and names no edits. When the Plan cannot be read after a
save, its fields are read-only until it can
([Plan autosave](../../../docs/plan-autosave.md)).

A save is for the draft on screen when its value was typed. If another draft takes
its place, or another window changes the same field meanwhile, the save is not
sent. This covers a save that waits behind another one and a value typed before
the change came in. The field keeps the typed value, except a quantity in another
draft: its row shows that draft's quantity, and the list names the typed one.

Only a draft shows its Parts. With none open the list says that it cannot tell
whether the accepted Plan holds a Part edit, and a new draft settles that.

The Sources tab lists each layer's Source and the revision the Accepted Plan
used, then each Source's files grouped as in Library, with a thumbnail beside
each STL (`src/library/BuildSources.tsx`). The Machine tab (`src/builds/BuildMachine.tsx`)
shows authoritative Build progress and Plan links beside each attached Source's
`.step`/`.stp` assemblies, reusing Library's Rust `readStepPartTree` cache and
adding client-side part filtering without a second Plan or machine lifecycle. Nothing on Overview or Machine changes data.

- **Order fields follow the Orders Module.** `useModule` (`src/core/modules.ts`)
  reads the Module list from `GET /health`. Orders on shows the Order column and
  the Overview's order fields; Orders off hides them and says so with a link to
  Settings. While the core has not said, neither shows. The Builds screens have
  no Module of their own, so the whole-screen Module-off state does not apply.
- **No customer name or due date.** No Rust route or table holds them yet, so
  the list has no columns for them.
- **Open tasks and next action** come from the shared Rust workflow projection
  (GRE-1123), the read Today and MCP use (`src/core/workflow.ts`). The list reads
  `GET /api/v2/tasks` once: each open Build has one task, its next action, shown
  with "Needs you" when the projection marks it for attention; a Build the feed
  lists as unavailable (its stored data failed a check) shows "Not available"
  with the reason; a Build missing from the feed shows "Nothing open". The list keeps the core's Build order and
  never re-ranks by the feed. Overview reads `GET /api/v2/plans/{id}/workflow`:
  the next action and reason, and the count of open decisions, the sum of the
  stages' `task_count` (a next action such as Prepare Production is not a
  decision, so the count can be 0 beside it). If the feed or the workflow read fails, the Builds stay
  readable and that part says it could not load, or could not refresh and
  keeps the last next action with its time, with a Retry.
- **States.** Both screens map their query through `queryScreenState`
  (`src/screen/queryState.ts`): loading, empty, error with the last-known data,
  its time and Retry, and offline with what was loaded. The Plan tab also shows
  the error state when a refresh has had no answer for 15 seconds. A Build ID that is not a
  positive safe integer, or that the core answers 404 for, is Not found.
- **Keyboard.** Up, Down, Home and End move focus between the Build links. Rows
  are keyed by Build ID, so a refetch keeps focus where it was.
- **Large lists.** Every row renders; rows off screen use
  `content-visibility: auto` so they skip layout and paint. A row off screen
  does not request its Source thumbnail. This was chosen from
  `test/browser/builds.browser.mjs` on 10,000 Builds on a 4-CPU cloud host:
  WebKitGTK showed the first row 2.0 to 3.5 s after navigation (fetch, schema
  check and render of all rows) and moved focus to the next row by the next
  frame in a median of 17 to 38 ms (max 89 ms); headless Chromium took 1.2 to
  2.1 s and a median of 67 to 108 ms. There is no approved latency budget, so the check records the
  numbers and fails only on a missing row, next actions that never load, or
  misplaced focus. Revisit
  virtualization if a measurement says otherwise.

## Build Checkoff tab

`/builds/:id/checkoff` (`src/builds/BuildCheckoff.tsx`, `src/builds/checkoff.ts`)
records printed and assembled units by hand, with no printer link. It reads
`GET /api/v2/plans/{id}/checkoff/units`, which lists every included Part of the
accepted Plan with its durable printed and assembled counts. It also lists each
Required unit with its head Plate (GRE-1196). The tab reads no farm, printer or
Spoolman route, so it works with those Modules off.

- **Burst keys.** `P`, `F`, digits, `Space` and `Shift` act on the focused unit:
  - `P` marks every unit on that unit's head Plate.
  - `F` marks every unit of its Part.
  - `0` to `9` set its Part's count from the lowest unit and clear the rest.
  - `Space` or a click flips one unit. With `Shift`, every unit from the last one
    flipped takes the new state.

  `P` on a unit that is on no Plate says so and picks nothing. When the Plan has
  no accepted Plate layout, the tab says `P` is unavailable.

- **Printed or assembled.** "Mark printed" and "Mark assembled" choose which flag
  a burst sets, and switching clears the picks. In assembled mode only printed
  units can be picked.
- **Preview.** Before anything is sent, the preview lists what each Part gains or
  loses, computed as the core computes it. Printed units fill from the left, so
  printing a unit prints every lower one, and clearing one clears every higher
  one and its assembly. A pick that both prints and clears units of one Part is
  named and has no Record button, because the core refuses it.
- **One burst, one Undo.** "Record N picked units" sends one
  `POST /api/v2/plans/{id}/checkoff/bursts` with the accepted basis and a new
  idempotency key. The tally shows the receipt's counts and one Undo, which sends
  `/bursts/undo` with the receipt's undo token
  ([Manual Checkoff bursts](../../../docs/records/d19-publication-client.md#manual-checkoff-bursts-gre-1191)).
  Checkoff is not a Plan change and never goes through the Accept gate.
- **Retry and refusals.** A send that got no answer is resent up to twice with
  the same key and the same body. After that, the alert's Retry resends it again
  with that key, so the core replays the first receipt instead of counting twice.
  Until that Retry settles, Record is hidden, because a new key could record the
  same picks as a second burst and lose the first burst's Undo. Undo keeps the
  lost send's alert and Retry in view. A reread follows every send, and it drops picks that already match the stored
  state. A refusal from the core (4xx) shows its detail and no Retry. This covers
  a stale basis, a burst already undone, and an undo that a later change blocks.
  A resent undo that finds its burst already undone after a lost answer counts
  as done.
- **States and access.** Loading, error with the last-known units, and offline
  use the screen template. Offline, Record and Undo stay focusable and do nothing,
  with the offline reason beside them, and nothing is queued. Unit checkboxes
  are named "<file> unit N", and Checkoff targets are at least 44 px.

## Today

`/today` (`src/today/TodayScreen.tsx`) reads `GET /api/v2/printer-checkoff`,
`GET /api/v2/tasks` and, with the Farm module on, `GET /api/v2/printers` for
printer names and link state. It rereads the results, tasks and printers every 30 s,
so a print that ends or a link that drops shows up without a reload.

- **Hero task.** When printer results wait in `awaiting_verify` with pending
  units, the hero is "Clear N beds and confirm what came off", the reason names
  the printers it frees, and each bed lists what confirming it marks: one line
  per Part with its file name, the count and the unit numbers (`unit_index` + 1).
  With no bed waiting, the hero is the top task from the shared Rust ranking,
  with its reason and counts, and the ranked list holds the rest.
- **Confirm one bed.** "Confirm <printer> bed" sends one
  `POST /api/v2/printer-checkoff/verify-batch` with one bed and a new
  `crypto.randomUUID()` idempotency key, confirming every pending unit of that
  result.
- **Clear beds burst** (`src/today/ClearBeds.tsx`, `src/today/beds.ts`). Each
  bed lists its pending units as checkboxes. On a focused unit, `P` picks every
  unit on its bed (the plate), `F` every unit of its Part on every bed, and `0`
  to `9` that many of its Part, lowest unit first, dropping the rest of that
  Part. `Space` or a click toggles one unit; with `Shift`, every unit from the
  last one toggled takes the new state. The preview says how many units on how
  many beds will be marked, and what each Part gains, before anything is sent.
  "Confirm N picked units" sends every picked bed in one verify-batch request
  with one key, and the tally carries one Undo for the whole burst. Rejecting
  units stays in the Build Checkoff tab (GRE-1121).
- **Progress fills from the left.** The core refuses a Part's unit while a lower
  unit of that Part is still pending (400 "Confirm must include lower incomplete
  units first"). When a pick or a bed's confirm skips a lower pending unit shown
  on another bed, Today names those units before the send, and "Pick them too"
  adds them to the burst. It never adds them on its own. A lower unit that no bed
  can confirm now is named too: one on a print still running (`watching`) as still
  printing, and one on a failed, dismissed or rejected result that no other result
  confirmed and no running print is reprinting as "not confirmed on any print Today
  shows". Each unit is named once. The core refuses those
  confirms unless the unit was completed another way. A lower unit on no loaded
  result is unknown to the UI; the core's 400 detail shows instead.
- **Burst limit.** One verify-batch carries at most 50 beds. A bigger pick shows
  that limit in place of Confirm. A send refused by the client contract is never
  resent. Sent picks stay picked until the core confirms the burst, so a click
  while another confirm is in flight, or a refusal, leaves them to fix and send
  again; units picked while a burst is in flight stay picked after it succeeds.
  A pick whose unit a reread no longer lists as pending is dropped, so an Undo
  never brings back a pick that was already sent.
- **Retry.** A send that fails without an answer from the core (a network error
  or a lost answer) is resent up to twice with the same key, and the alert's
  Retry resends it again with the same key. The core answers a repeated key
  with the first receipt and writes nothing, so a retry never counts twice
  ([Checkoff bursts](../../../docs/records/d19-publication-client.md#checkoff-bursts-gre-1090)).
  A refusal from the core (4xx) shows its detail and no Retry. Until a bed's
  confirm gets an answer, confirming that bed again reuses its key, so a write
  that landed while its answer was lost replays its receipt and Undo instead of
  being refused as already verified. The key is kept only while a reread still
  lists every unit of that burst as pending; once one is gone, confirming the
  same units later uses a new key, so a burst undone elsewhere is not answered
  with its old receipt. The alert's Retry rereads the results first and follows
  the same rule while every sent unit is listed. A burst is all or nothing, so
  only when the reread lists none of its units did the write land, and Retry sends
  the same request and key so the core replays the receipt and Undo; when only some
  are gone, another write confirmed them, and Retry sends the units still waiting
  as a new burst. A confirm that resent several bursts applies this to each burst. Picks that only overlap bursts that got no answer reread
  the results first: every one of those bursts that landed (none of its units is
  waiting any more; a burst is all or nothing) is resent with its
  key, so the core replays each receipt, and one Undo undoes them all (if the
  core refuses one of them, the others keep their receipts and Undo, and an alert
  names the refused printer), and the picks they do not cover go with them as a
  new burst; if none did, the picks the reread still lists as pending go as a new
  burst. This works only until a reread: a reread that shows a lost burst landed
  drops its key and its bed leaves Today, and then only the alert's Retry (while
  no newer confirm has replaced it) resends it with its key and brings back its
  Undo. A 409 `burst_undone` for a burst undone
  elsewhere leaves the picks picked. If the
  reread fails, nothing is sent, an alert says so, and that burst keeps its key,
  so confirming again can still reach its receipt and Undo. When a resend
  reuses the key of a burst undone elsewhere, the core refuses it with 409
  `burst_undone` and writes nothing; Today says nothing was marked instead of
  showing the tally and Undo, and the next confirm uses a new key. When other
  bursts in the same resend were answered, their tally and Undo show and a
  notice names the printers where nothing was marked. Keys come from
  `crypto.randomUUID`, or from `crypto.getRandomValues` where the page is not a
  secure context (a shared core over plain HTTP). One write runs at a time:
  Confirm and Undo do nothing while the other is in flight or a confirm is
  rereading. A resent Undo whose first answer was lost
  gets 409 "already undone"; Today counts that as done and rereads.
- **Undo.** The tally, "Confirmed N units from <printers>.", sits in a polite
  `role="status"` region that is in the page before any confirm, beside an Undo
  button. When the tally covers several bursts, Undo sends their tokens one by one,
  newest first, because the core refuses to undo a burst a later write depends on;
  if one fails, the tally keeps only the bursts still confirmed. Undo sends the receipt's `undo_token` to
  `POST /api/v2/printer-checkoff/verify-batch/undo`; the core restores the
  links, progress and outcomes, or refuses with 409 and a reason.
- **Printer links down.** Confirming a bed needs no printer. A bed whose printer
  the farm read shows unreachable, not set up, manual or unknown, or does not
  name, says to confirm by hand what came off. Results still `watching` on such
  a printer are listed under "Prints the app cannot see finish" with a link to
  the Build's Checkoff tab, so no print drops out of sight. The same happens,
  with its own reason, while the farm read is pending ("Printer links not read
  yet"), when it fails ("Printer links could not be read"), and when the Farm
  module is off ("The Farm module is off").
- With the core offline every confirm, Undo and Retry is disabled with the
  offline reason (`MutationButton`).
- **Tests.** `src/today/Today.test.tsx` runs against a fake core that applies
  verify-batch and undo like the Rust routes, including the replay of a
  repeated key and the 409 `burst_undone` for an undone one, and counts the requests and marked units.

## Farm and the pulse line

One `/ws/printers` socket, opened by `PrinterStreamProvider`
(`src/farm/printerStream.tsx`) for the whole frame, feeds both the pulse line and
the Farm screen. No screen polls for printer state.

- **Frames.** The generated client covers HTTP routes only, so the frame envelope
  (`snapshot`, `printer`, `removed`, `heartbeat`) is a Zod schema in
  `printerStream.tsx`. The printer's `display` and `reason` reuse the generated
  `PrinterState` and farm-read reason schemas. A frame that fails the schema, or
  a `seq` that does not follow the last one, drops the socket.
- **Reconnect.** A closed socket, or one quiet for two heartbeats plus 5 s
  (including one that never opens), counts as down. A resumed socket counts as
  live once it opens, because a resume that missed nothing gets no frame until
  the next heartbeat. The provider reconnects after 1, 2, 5, 10, then every 30 s, with
  `?stream=&since=` so the server replays what was missed or sends a fresh
  snapshot ([Printer stream](../../../docs/printer-stream.md#resume)).
- **Pulse line** (`src/farm/PulseLine.tsx`). One icon, word and count per display
  state that has printers, in the order Rust declares the states. The whole line
  is a polite live region, so a screen reader hears both new counts and the
  switch to "Live updates down". Before the first snapshot it says "Printer counts not loaded", never
  zeros. While the stream is down it keeps the last counts and says "Live updates
  down. Last known" with the time of the last frame.
- **Farm** (`/farm`, `src/farm/FarmScreen.tsx`). Reads `GET /api/v2/printers`
  once for each printer's model and integration, and again only when the stream
  names a printer that read does not contain (one read per added printer, never
  polling). Once the stream has
  sent a snapshot, it decides which printers exist, their state and their
  last-heard time, and every
  banner names the stream's last frame time. If the farm read fails, the
  streamed rows still show, with an alert and a Retry for the missing models and
  integrations. The stream sends a printer only when its state changes, so a
  printer it reports as answering shows the time of the stream's last frame
  (heartbeats included) as last heard; a printer with a reason (awaiting
  status, unwatched, unreachable) keeps the stream's own last-heard time, or
  Never. Each row
  shows the summary status (icon and word from `PrinterStatus`) and, in their own
  columns, the execution state with progress, the bed state and the last-heard
  time ([Farm reads](../../../docs/farm-reads.md#printers)). A printer that is not
  watched live says why in words, naming the integration: a Bambu printer reads
  Manual, "Print Partner cannot watch Bambu printers yet", and a printer with no
  integration reads Not set up. While the stream is down a banner says the
  states are the last known, with that time, and each row keeps its last-heard
  time. Farm module off (from `GET /health`) shows the Module-off state.
- **Match prints** (`/farm/match`, `src/farm/MatchReview.tsx`, linked from Farm). Reads
  `GET /api/v2/printer-checkoff/unattributed/suggestions` and lists every finished
  print the app could not match in three groups: Exact, Likely and No suggestion
  ([Farm reads](../../../docs/farm-reads.md#match-suggestions)). Each row names the
  file, the printer, what Apply would do (claim for the suggested Build, or
  dismiss; the claim matches against the whole Build, so a suggested plate is shown as
  evidence only) and what the suggestion rests on, in words. Only rows with
  `starts_checked` (Exact) start checked; Likely and No suggestion start
  unchecked, and nothing is claimed or dismissed until a group's Apply is pressed.
  Each group has Check all, Uncheck all and one Apply. Apply sends one request per
  checked print: `POST .../unattributed/{id}/claim` with the suggested Build for
  Exact and Likely rows, `POST .../unattributed/{id}/dismiss` for rows with no
  suggestion. A second press while Apply runs is ignored, and a print an Apply
  resolved leaves the list at once, before the reread answers. A refused print stays
  checked with the core's reason under it; a print that answers "Print already
  claimed" is reported as already claimed, never as claimed now. The core claims
  every open print of the same file on that integration together (read from
  `GET .../unattributed`), so reprints of one
  file are counted as claimed by the Apply that claimed them, with one request.
  If that list cannot be read and the last list read does not hold a print, that
  print answering "Print already claimed" after this Apply claimed the same file
  name is still counted as claimed by it, whatever its integration. Otherwise a
  print of the same name on another integration, or one missing from a fresh
  list, that answers "Print already claimed" is reported as already claimed. Any
  other refusal, such as a print dismissed elsewhere, stays checked with the core's
  reason. Applying one group
  leaves the other groups' checks and reasons as they were, and the outcome stays
  shown when the last print is resolved. The list rereads after every Apply. Farm module off shows the Module-off state; a core that lists no Farm
  module is read as on, as Farm does.
- **Tests.** `src/farm/Farm.test.tsx` drives a fake socket (`src/testSockets.ts`,
  installed for every test by `src/testSetup.ts`) and counts requests: ten
  minutes of heartbeats and one state change make no second printer read.
  `src/farm/Match.test.tsx` covers UI5-03 against a fake core with the claim
  and dismiss routes.

## Fonts and type

The UI bundles IBM Plex Sans 400/500/600 and IBM Plex Mono 400/500 as WOFF2 files
in `src/fonts/`, latin and latin-ext subsets, and makes no font request to any
other origin. The files are unmodified copies from `@fontsource/ibm-plex-sans`
and `@fontsource/ibm-plex-mono` 5.3.0 (OFL-1.1). `src/fonts/OFL.txt` and the
IBM Plex section of `THIRD_PARTY_NOTICES.md` carry the licence. To change a
file, copy it from a newer Fontsource release, update `fonts.css`, the version
here and the notices section, then run `npm run docs:licenses` from `web` so the
server's copy of the notices matches.

- `src/fonts/fonts.css` declares the faces. Sources are relative WOFF2 URLs only,
  with no `local()` and no remote URL; `test/fonts.test.ts` enforces that.
- `src/theme/tokens.css` defines `--font-sans` and `--font-mono`, naming the
  bundled families. `src/typography.css` holds the heading weights and the `.num`
  class: Plex Mono with `font-variant-numeric: tabular-nums`. Use `.num` for
  counts, ETAs, grams, IDs and order numbers.
- `/type` renders every face and figure role, for screenshot checks.
- `npm run test:browser` (after `build`) checks for zero requests to another
  origin in Chromium and WebKitGTK; see the
  [CI guide](../../../docs/development/ci.md#replacement-ui-package).

The build emits 10 font files, 176,284 bytes in total. A page in latin text
loads only the latin files it uses, at most 5 files and 100,620 bytes.

## Import boundary

The ESLint rule `print-partner/ui-boundary` (`web/eslint-rules/ui-boundary.js`)
applies to every file in this package. It fails:

- any relative import that resolves outside `web/apps/ui`, such as
  `../../web/src/App` or `../../../packages/contracts/src/index`;
- any `@print-partner/*` package that is not on its allowlist, including
  `@print-partner/contracts`, `@print-partner/domain`, `@print-partner/server`
  and `@print-partner/web`.

Production modules cannot import or re-export `*.test.*`, `*.spec.*` or
`*.test-utils` modules, files under `test/` or `src/test/`, or the Vitest setup
files `testSetup.ts` and `testSockets.ts`. The rule checks literal paths,
including dynamic imports, with or without a file extension.

`test/boundary.test.ts` plants each of those imports and expects the rule to
fail it. Do not add `paths` or Vite aliases that point outside this package.

### Layers inside `src` (GRE-1537)

The same rule keeps three layers apart inside `src`:

- **Screens:** `auth`, `builds`, `farm`, `library`, `settings` and `today`. A
  screen folder may not import another screen folder.
- **Shared layers:** `core`, `frame`, `screen`, `status`, `theme`, `type` and
  `fonts`. A shared layer may not import a screen. Any other new folder under
  `src` counts as a screen until it is added to `SHARED_LAYERS` in the rule.
- **Composition:** the files directly in `src`: `App.tsx`, `routes.tsx`,
  `main.tsx`, `csp.ts`, `index.css`, `typography.css` and the test setup
  (`testSetup.ts`, `testSockets.ts`). An import of a folder, such as
  `../builds`, counts as that folder. Only composition may import it.
  Test files (`*.test.*`, `*.test-utils.*`) may too, because a screen test
  renders the composed app through `../App` and `../routes`; the two screen
  rules still apply to them.

A helper that two screens need goes in a shared layer, never in one of the
screens. The 16 cross-layer imports that existed when the rule landed are
recorded in `web/eslint-suppressions.json`, a count per file. When you remove
one, run `npx eslint . --prune-suppressions` from `web/` and commit the lower
count. A new one fails lint. `npm run lint` in this package runs ESLint from
`web/` (`cd ../.. && eslint apps/ui`), because ESLint looks for the suppressions
file, and matches its paths, from the directory it runs in.

## Choices

- **Router:** React Router 7 (`react-router`), the library `apps/web` already
  uses. The Builds slice compared it with TanStack Router on paper and kept it:
  nested routes cover the Build tabs, the read-only screens have no search
  parameters that need typing, and TanStack Router is not in the lockfile, so
  it would add a runtime dependency for no current need.
- **Server state:** TanStack Query 5 is the one cache. Routes and core calls
  must not keep a second copy.
- Both were already in `web/package-lock.json`. `zod` is a direct dependency
  too, because the UI parses `/ws/printers` frames with the generated schemas;
  it was already in the lockfile through `@print-partner/rust-client`.

## Generated Rust client

`@print-partner/rust-client` is the one workspace package on the boundary
allowlist. `readCore(name, params)` in `src/core/rust.ts` is the typed read: it
fills the generated route's path through `fetchCore`, so the same-origin rule
holds, and parses the body with the route's generated schema. A body that fails
the schema is a `ContractError`, shown as an error, never a partly typed value.
`CoreError.status` keeps the HTTP status.

## Printer status

`src/status/PrinterStatus.tsx` renders a printer state as an icon plus a word.
The states, labels, Lucide icon names and colour tokens come from
`printerDisplayDescriptors` in the generated client, which Rust's
`pp_domain::printer_display_state` produces. Do not add a state, label or
colour here; change the Rust enum and regenerate.

- The icon map is keyed by the generated icon names, so a new Rust icon fails
  `typecheck` until it has a component.
- `printerStatusPresentation` throws on an empty label instead of rendering an
  icon-only or blank status.
- Each descriptor names a `--status-*` token defined in `src/theme/tokens.css`
  for every theme (see `docs/product/ui-tokens.md`). Cyan
  is reserved for focus, selection and the primary button, so
  `PrinterStatus.test.tsx` fails if a status token is a cyan hue.
