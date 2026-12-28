# Completing the workshop

This 0.2 plan follows the [initial 0.1 plan](plan.md) at dfd6e40ac. See [the results and limits](coverage.md). Use the [original daily loop](https://github.com/Print-Partner/PrintPartner/blob/2033d3e5af1e9e8eda14967b0e9eb22c10aa1d94/docs/product/daily-loop.md), [storage decisions](https://github.com/Print-Partner/PrintPartner/blob/2033d3e5af1e9e8eda14967b0e9eb22c10aa1d94/docs/adr/0016-rust-owns-its-data-formats.md), [sharing rules](https://github.com/Print-Partner/PrintPartner/blob/2033d3e5af1e9e8eda14967b0e9eb22c10aa1d94/docs/network-sharing.md), the December 11 roadmap and open product requirements checked on December 28. The earlier workbench study stays open. No changes to the previous product or real installations.

## Data boundaries

1. An owner inspects a full backup or a stopped copy before importing. A private reader turns checked, local snapshots and typed SQLite rows into journal events. A missing source or uncertain identity must fail before publication. Commit only into an empty workshop, bound to the inspection. No credential, active send, automatic deduction or remote path comes with the transfer. The alternative of mounting an older database permanently would give two schemas responsibility for the same edits.
2. Keep inspection, machine observations, maintenance and user decisions distinct. Exposure and discovery are opt-in. When a printer disappears, its unobserved interval is unknown. Acknowledging an alert cannot credit work. Reordering, requeuing and moving a job never dispatch it. Check a fresh target before explicit dispatch. Make an interrupted outcome survive restart.
3. Local source changes become reviewable revisions. Limit reads to the owner's chosen source. Show model and document failures without losing the original files. Check that changed parts require review.
4. A connected window remembers its target and has no local writer. Sharing adds an authenticated listener to the existing Rust process. Its shutdown closes its own connections. No second local database, background printer send or public listener on first launch. Keep connection choices and OS privileges out of backups.
5. Build separately versioned, private test packages with the same Rust service and UI. Identify release channel, schema, binary and platform explicitly. Reject mismatched updates. Preserve existing data on upgrade and removal. Keep native signing and hardware evidence separate.

## Evidence

Use only disposable workshops, public specifications and local simulators. Exercise CLI and browser refusal, interruption, retry, restart and recovery paths. Reopen the final package independently. Check source identity, launchers, service and image. No real print, owner credentials, production cutover or public release. Preserve single-owner access, disabled external connections and the roadmap decisions on unattended chaining, multi-user use, plugins, external chat, reporting, feedback and unapproved Bambu send mechanisms.
