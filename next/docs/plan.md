# A new local Print Partner

This was the 0.1 plan. The [0.2 follow-up](continuation.md) adds an optional one-time import into a new workshop. See [current coverage](coverage.md).

Build from product evidence only. Work in this independent Rust project on the research branch. Keep the installed product, application data and earlier studies separate. No migration or live printer tests. The original product and current decisions provide the requirements. The fresh Rust workbench supplies interaction examples and its new geometry renderer.

## Decisions before implementation

A maker opens Builds, chooses an order or a personal project, makes a proposal, checks its physical effect and accepts one revision. An inspection is a separate action. A typed command carries a request ID and the version the user actually saw. A refusal leaves everything unchanged. Repeating the same request after losing a reply returns the recorded outcome. A revision preserves the IDs on unchanged requirements. If reducing a quantity would remove verified work, flag the exact pieces. Refuse to remove fitted pieces. Require explicit resolution before moving credit to changed geometry. Keep earlier versions accessible.

Two designs could support that. A browser database with a Rust rules module gives an offline file but requires another authority for desktop and headless use. A single embedded Rust application with a local SQLite journal hides files and transactions behind one command interface. Its typed transitions let a second client reuse the rules. Choose the latter. Desktop launches the local host and a dedicated window. The headless binary serves the same UI. Keep devices disabled until explicitly configured. Record admission to send before the only external effect and recover any uncertain outcome through reconciliation.

## Sources and verification

The upstream research baseline is 2033d3e5af1e9e8eda14967b0e9eb22c10aa1d94 after rebasing onto bd1769385526c517903608da57b761101ef13740. The original reference is b2b449fa1df7153b61300721feedbb1eb9c0e061. See the [workflow](https://github.com/Print-Partner/PrintPartner/blob/2033d3e5af1e9e8eda14967b0e9eb22c10aa1d94/docs/product/daily-loop.md), [interaction rules](https://github.com/Print-Partner/PrintPartner/blob/2033d3e5af1e9e8eda14967b0e9eb22c10aa1d94/docs/product/ui-ux-target.md), and the internal Designer Hub, feature inventory, December plan, order decision and current Linear requirements. Check the needs behind the tickets independently of old internal routes. Owner-held deployment, platform signing and real hardware checks are separate from development. Do not enable community sharing, multiple users or analytics.

1. Prove restart-safe acceptance, edits, receipts, reversal and independent restore on a synthetic kit. Check malformed files, races and abrupt interruption.
2. Walk through the Builds list with Orders off and on, revisions, choice changes, replacement review, presets, partial production, reprints, stock, assembly and mixed batches. Check exact IDs after restart.
3. Add file exchanges, plate changes, jobs, proposals, integrations, sharing and recovery with explicit boundaries. Exercise offline providers and simulated ambiguous responses. Never infer completion from a printer status.
4. Use the assembled application in a browser and container on disposable data. Check keyboard flows and narrow viewports. Record concrete evidence against requirements, including what remains unverified.

## Brief coverage and shop tasks

The original inventory distinguishes an unresolved decision, a requirement supported by parts and an actual task such as test fitting or wiring. Keep these separate. A requirement names a group of part slots and a rule about how many choices or copies belong in it. Rust evaluates current parts. The owner can adjust a draft or record a reason to proceed with a difference. Bind each exception to the rule and contributing parts so later edits reopen it. Keep the customer's original request verbatim. Normalize it for comparison only. Derive the same audit in Plan review and assistant responses. Keep checklist completion independent from geometry, revision acceptance, verified pieces and fit. Never duplicate private decisions or completed tasks with a kit.

Check missing and excess choices, stale exceptions after a quantity change, malformed assistant input, cancellation, repeat receipt, restart, undo of checklist completion and a duplicated kit.
