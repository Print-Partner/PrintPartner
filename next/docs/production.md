# Production in Print Partner Next

A builder should be able to answer three questions from one screen. What can I make next? Which printer needs me? What came off the bed?

## Find the next job

Open **All production**. Each build shows how many physical copies still need inspection. The count above the list follows your search, printer and task filters. Drafts without an accepted plan contribute zero copies. For example, a build with 8 of 24 verified and a second with 0 of 24 leave 40 copies to verify.

Choose **Needs attention** to find unresolved sends, print reports and other interruptions. Select the action on a build to open its next task. In **Printer queue**, select **Review job** to inspect one job or **Show linked builds** to filter the list. On a phone, **Jump to queue** skips the build cards. **Settings → Preferences → Start page** can make this your home screen.

## Review what came off the bed

1. Enable communication for a configured printer. The host waits 30 seconds between polling rounds. A reading already showing a finished job on first connection establishes a baseline. A run that starts and ends between readings can go unseen.
2. Look for **Detected prints** in Today, Farm or All production. The time shown is when the host saw the result. If the printer went idle without reporting an outcome, check its history. For PrusaLink, an active job can supply its full filename through the [job endpoint](https://github.com/prusa3d/Prusa-Link-Web/blob/master/spec/openapi.yaml#L64).
3. Resolve an unknown send before matching it. Check the proposed file, printer and build. A failed run and a successful retry of the same upload can have separate reports. For a print started elsewhere, choose the build or match it later. Dismiss a duplicate without changing the queue.
4. Confirm the outcome, then inspect the physical pieces. The report alone grants no credit and never starts a print. Unreviewed reports stay on this host through restart. Confirmed records travel with the workshop history.

## Choose how to slice

On the host, open **Settings → Slicer profiles**. Desktop looks for PrusaSlicer, OrcaSlicer and Bambu Studio configurations at startup. The library checks enabled folders every four seconds. Use **Sync now** after editing a file. Pause a folder to leave it out. Installed profiles are read-only. To change the settings here, create a workshop profile or copy the supported fields from an existing one. Local profiles and defaults stay on this host.

For nonstandard locations, repeat `--slicer-profiles prusa=/absolute/folder` with `prusa`, `orca` or `bambu` as needed. You can also set `SLICER_PRUSA_DIR`, `SLICER_ORCA_DIR` or `SLICER_BAMBU_DIR`. For a container, mount read-only folders at `/slicer-profiles/prusa`, `/slicer-profiles/orca` or `/slicer-profiles/bambu`. Choose real directories without symlinks.

- **Desktop.** Supply `--slicer /absolute/path/to/app` for each trusted executable. Choose **Slice → Open in desktop slicer** on a plate. The app receives the 3MF. Choose printer, material and process there. A partial INI can change the active printer when [PrusaSlicer loads a configuration](https://github.com/prusa3d/PrusaSlicer/blob/version_2.9.4/src/libslic3r/PresetBundle.cpp#L900-L905), so Print Partner leaves those settings to the desktop application.
- **Service.** Configure [the optional PrusaSlicer service](../README.md#optional-tools) under **Settings → Slicing**. Choose a process on the plate. Only the displayed layer height, walls, infill percentage and top and bottom layer counts override the service settings. Inherited presets supply only values written explicitly in the selected file. Profile scripts never transfer. After a profile or plate changes, reopen the plate and review the current settings.
- **Queue.** Review the output against the real machine and material. From **Slicing jobs**, choose **Queue G-code** for a current result. The host checks the downloaded bytes. The queue form selects the plate's assigned printer and warns if you change it. A separate confirmation is required to send anything.

## Export sorted STLs

In **Export**, choose all, remaining, selected copies or a batch. Open **Group by filename**. The Milo rules match the end of the filename before `.stl`, ignoring case.

| Example | Folder |
| --- | --- |
| `cover-A.stl` | Aesthetic |
| `brace-SS.stl` | Semi-structural |
| `frame-S.stl` | Structural |
| `spacer.stl` | Unassigned |

Edit suffixes or set a per-file exception. A selected file that matches several different groups needs a decision before download. Filter by group or color role and choose which folder comes first. Check the count and paths, then choose **Download sorted STLs**. **Save groups** keeps one named set of rules and exceptions per build. Filters and folder order apply to the current export. Renaming a group carries its exceptions and selection along. A replacement source or changed file loses the old exception when you accept the new plan.

## Interface review

The desktop view keeps printer jobs beside the build list. At phone width, the task filters wrap and each card gives the progress meter its own line. The queue shortcut moves keyboard focus to the printer list. The review also led to a destination warning in the queue form, an explicit list of inherited profile overrides and separate actions for recording a print and inspecting pieces. The [workshop scenario](../tests/workshop.cjs) exercises the two-build example and both widths.

## Decisions and checks

1. Derive **All production** from accepted revisions, outstanding copy IDs, stock estimates, queue order and the latest farm report. Keep drafts separate. Filter by next task, printer and text. Reuse the build, queue and inspection actions so there is one place to enforce each write. Check two builds, a draft, a manual printer, a connected printer and the empty states at phone and desktop widths.
2. Fold status samples into a local run per printer connection. A terminal sample proposes an outcome, an idle gap asks for a decision. Link only attributable files and show ambiguous cases. Keep uncertain sends in reconciliation. Persist a stable ID across restarts and duplicate polls. Only owner confirmation calls the existing farm command. Physical inspection is separate. Exercise repeated, interrupted and concurrent reviews with a loopback simulator.
3. Discover conventional slicer folders and support explicit installations. Sync bounded, read-only profile metadata. Keep executable choice and trusted service configurations under host control. Never pass arbitrary settings or scripts from a discovered file to a process. Check missing, changed and malformed profiles, the plate handoff and a real local slice.
4. Use one Rust classifier for filename preview and ZIP creation. Keep one named rule set per build. Support Milo, overrides, color and group filters and both folder orders. Reject unresolved conflicts in the requested selection. Check the manifest against actual archive members and the accepted copy IDs.

A second production queue would drift from the farm. A background process marking pieces complete could hide failed prints. Both would make restart recovery harder. Use disposable workshops for verification and leave real printers disconnected.
