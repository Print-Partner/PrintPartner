# Production in Print Partner Next

A builder should be able to answer three questions from one screen. What can I make next? Which printer needs me? What came off the bed?

## Decisions and checks

1. Derive **All production** from accepted revisions, outstanding copy IDs, stock estimates, queue order and the latest farm report. Keep drafts separate. Filter by next task, printer and text. Reuse the build, queue and inspection actions so there is one place to enforce each write. Check two builds, a draft, a manual printer, a connected printer and the empty states at phone and desktop widths.
2. Fold status samples into a local run per printer connection. A terminal sample proposes an outcome, an idle gap asks for a decision. Link only attributable files and show ambiguous cases. Keep uncertain sends in reconciliation. Persist a stable ID across restarts and duplicate polls. Only owner confirmation calls the existing farm command. Physical inspection is separate. Exercise repeated, interrupted and concurrent reviews with a loopback simulator.
3. Discover conventional slicer folders and support explicit installations. Sync bounded, read-only profile metadata. Keep executable choice and trusted service configurations under host control. Never pass arbitrary settings or scripts from a discovered file to a process. Check missing, changed and malformed profiles, the plate handoff and a real local slice.
4. Use one Rust classifier for filename preview and ZIP creation. Keep one named rule set per build. Support Milo, overrides, color and group filters and both folder orders. Reject unresolved conflicts in the requested selection. Check the manifest against actual archive members and the accepted copy IDs.

A second production queue would drift from the farm. A background process marking pieces complete could hide failed prints. Both would make restart recovery harder. Use disposable workshops for verification and leave real printers disconnected.
