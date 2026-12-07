# Replacement UI empty-state actions

The replacement UI keeps an empty read distinct from loading, offline and failed
reads. Every empty state names the next useful action. A next action navigates,
changes a local filter, or opens a create dialog. It never accepts a Plan,
confirms printed units or sends a printer command.

## Empty states and their next action

| State | Next action | Effect |
| --- | --- | --- |
| Today has no ranked tasks | View Builds | Opens `/builds` to inspect existing Builds. |
| Builds has no Builds | Create Build, and the first-Build steps | Create Build is under the heading in every state and opens the [Create Build](ui-ux-target/builds.md#create-build) dialog (GRE-1401). The steps are `FIRST_BUILD_STEPS` in `planCopy.ts`, the list Help shows. |
| Create Build with an empty Library | Add a Source in Library | Opens `/library`. The dialog can still create a Build with **No base Source**. |
| No Builds match a due-date filter | Show all Builds | Selects All without changing any Build. |
| A Build has no layers (Sources tab) | Set base Source | Sends `setBuildBase` once with `expected_base_project_id: null` (GRE-1866). On `409` (`base_changed`) it reads the Build again to show the committed base; see [Set base Source](#set-base-source). With an empty Library it links to Library instead. |
| A Build has no layers (Overview) | Choose its base Source | Opens the Build's Sources tab. |
| Build History has no entries | Open Plan | Opens that Build's Plan tab. Shared `HISTORY_EMPTY` copy still explains snapshots and restore. |
| Farm Log has no entries | View Farm | Opens `/farm` to inspect the fleet. |
| Farm has no printers | Add a printer in Settings | Opens `/settings#printers`, where Add a printer lives. |
| A Module is off | See Modules in Settings | `ModuleOff` links to `/settings#modules`. |
| Command palette has no match | Clear search | Says the search matched nothing, suggests a screen name or "help", and clears the search back to every command. |
| Library has no Sources | Add Source | The message names Add Source, which is under the heading in every state and opens the Add Source dialog (GRE-1513). Create adds a Source record. A non-GitHub row can upload a ZIP (GRE-1725). A GitHub Source starts one sync (GRE-1728). |
| Library has no Source activity, and has a GitHub Source | Sync on its row | A successful sync appears as Updated, including a sync to the same revision. A failed sync of an existing Source appears as Sync failed. |
| Library has no Source activity, and only ZIP Sources | Upload ZIP on its row | A successful ZIP import appears as Updated when its revision becomes current. |
| A Source in Library has no files (no revision, or a revision with no files) | Upload ZIP, or Sync for a GitHub Source | The button presses that Source's own Upload ZIP or Sync control on its row, so the row's existing flow runs and the files view sends nothing itself. While the row follows an import or sync remembered in this browser, the view says it is running and shows no button. It follows that job's entry: when this tab reads the job's end, or another tab ends or replaces it, the view updates. A press that finds the row control missing or disabled says so (GRE-1867). |
| A Build's base or add-on Source has no files (Sources tab) | Upload ZIP in Library, or Sync in Library | Opens `/library/<id>`, where the Source's files view and row offer the action. When the Library's Sources are not loaded, the link is Open in Library (GRE-1867). |

Today renders its ranked-task empty message inside a successful checkoff read.
An empty task list does not imply that every Build is finished or ready to print.

The Rust core records these Source outcomes alongside history imported from Node
(GRE-1873). New entries carry the Source ID and display name. Failure details
are available in the sync job.

No Build tab is deferred. `routes.tsx` maps every tab path in `BUILD_TABS` to its
screen through a typed record, so a tab added without a screen fails the
typecheck instead of showing a placeholder.

## First run

From an empty install, Builds is empty and names Create Build. With no Sources,
the Create Build dialog links to Library. Add Source creates the Source, and a
ZIP row can then upload files or a GitHub Source syncs. Back on Builds, Create
Build preselects that Source as the base, and the new Build opens on its
Overview with the Source as its base layer. Help's **Your first Build** section
lists the same steps. `web/apps/ui/src/builds/FirstBuild.test.tsx` walks this
path on a scripted core with in-memory data.

The authenticated `/first-run` wizard (`web/apps/ui/src/first-run/FirstRunScreen.tsx`,
GRE-2155) guides first-run setup across four steps selected via `?step=`:
**Your data** (`data`), **Sharing is off** (`sharing`), **Printer probe** (`printer`),
and **First plate** (`plate`). Step states and completion are derived strictly from
live `GET /api/v2/first-run`, Sources, Builds, and Printers reads with no stored
browser preference. Navigating steps or choosing **Skip to Today** sends zero
mutations; **Printer probe** sends only read-only `POST /api/v2/printers/probe`
without saving credentials or starting a print, and **First plate** shows
`FIRST_BUILD_STEPS` and marks completion only once both Sources and Builds exist.
When `Today` has no waiting beds and no ranked tasks (`results.isSuccess`,
`beds.length === 0`, and `tasks.tasks.length === 0`), `FirstRunPrompt`
(`web/apps/ui/src/first-run/FirstRunPrompt.tsx`) shows a banner linking to
`/first-run` if `(sources.length === 0 && builds.length === 0)` or
`data_state === "imported"`, and suppresses itself cleanly if
`GET /api/v2/first-run` fails or returns `404`.

## Owned elsewhere

Settings' own empty states (no Modules reported, no integrations) belong to
GRE-1122. Read-only printer probing (`POST /api/v2/printers/probe`) is wired into
`/first-run` and Settings' Add Printer dialog, while LAN printer discovery remains
GRE-1370. Farm's empty state already points at Settings' Printers section.

## Set base Source

`PUT /api/v2/plans/{id}/layers/base` (`setBuildBase`, GRE-1866) requires
`expected_base_project_id` (`null` on a bare Build, or the current base Source
ID to move an existing base). Inside the SQLite write transaction, the core
checks that the stored base matches before any Source lookup or write, answering
`409` (`base_changed`) on mismatch and `400` when omitted or invalid. The
legacy `unconfirmedBase.ts` record and **Set a base anyway** workaround from PR
#1880 are removed because the core enforces the guard across tabs, reloads,
devices, and MCP/API clients.

On the Sources tab of a Build with no layers (`web/apps/ui/src/library/BuildSources.tsx`):

- Mount invalidates cached layers so stale zero layers never open the form; in-flight submits show `"Setting the base Source."` via `useMutationState`.
- Submits send `{ project_id, expected_base_project_id: null }`; on `409`, the UI shows `"A base Source is already set on this Build. Reading the Build again."` and re-reads the Build (or offers **Read again** if re-read fails).
- `web/apps/ui/src/library/SetBaseSource.test.tsx` covers valid sends, `409` conflict recovery (including failed re-read), delayed `502` retry -> `409`, in-flight navigation, core refusals, and mount-time re-reads.

## Capture and checks

Run the Rust-only evidence harness under a private X display, before and after
editing the UI:

```sh
xvfb-run -a scripts/evidence/run.sh --empty-states --module farm --module orders \
  --shot /today --shot /builds --shot /builds/1000/history --shot /farm/log
```

`--empty-states` changes only the harness-generated synthetic seed before startup.
It archives the seeded undated Builds, adds archived Build 1000
without history, and removes waiting checkoff links, the Farm log and the send
queue. Existing Plan histories stay intact. The capture selects Overdue on
Builds to show an empty filter; it does not change real data or issue a send.

Run the UI package tests, evidence harness tests, `xvfb-run -a just ci --fast`
and `just report --base origin/main`. Inspect every PNG before publishing it.
