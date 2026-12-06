# Architecture decision records

Each record states one accepted decision and why. A later record can refine,
amend or supersede an earlier one; the earlier file stays in place and this
table names the replacement. [Architecture](../architecture.md) applies the
current decisions to the target design.

| ADR | Decision | Status | Replaced or changed by |
| --- | --- | --- | --- |
| [0001](0001-model-build-workflow-as-preparation-and-making.md) | Model the Build workflow as preparation and making | No status line; in force | None |
| [0002](0002-keep-sources-and-plan-state-contextual.md) | Keep Sources and Plan state contextual | No status line; in force | None |
| 0003 | Number not used | No record in the repository history | Not applicable |
| [0004](0004-share-references-without-redistributing-models.md) | Share references without redistributing models | No status line; in force | None |
| [0005](0005-desktop-product-identity.md) | Keep one desktop product identity | Accepted for M0, 2026-10-12 | None |
| [0006](0006-autosave-text-contract.md) | Autosave text contains Unicode scalar values | Accepted modernization for the desktop contract boundary | None |
| [0007](0007-rust-crate-layout.md) | Record the Rust crate layout and dependency edges | Accepted record of the layout on 2026-10-13 | Ownership direction refined by [0009](0009-keep-crates-and-deepen-modules.md); its dependency evidence stays historical |
| [0008](0008-replace-the-old-screens.md) | Replace the old screens instead of porting them | Accepted 2026-11-02 | None. Supersedes parity-first screen delivery and the UI v11 sequence. Cutover is recorded separately in [0010](0010-whole-runtime-cutover.md) |
| [0009](0009-keep-crates-and-deepen-modules.md) | Keep current crates and deepen modules | Accepted 2026-11-02, amended 2026-11-03 | Amended by [0015](0015-shared-filesystem-portability.md), which permits a narrow `pp-os` |
| [0010](0010-whole-runtime-cutover.md) | Cut over the whole runtime with explicit rollback limits | Accepted 2026-11-02; acceptance window set 2026-11-15; production execution needs separate owner approval | Step 4, the migration to a Rust-owned copy, refined by [0016](0016-rust-owns-its-data-formats.md) |
| 0011 to 0014 | Reserved by a separate design proposal | Not adopted | Not applicable |
| [0015](0015-shared-filesystem-portability.md) | Share narrow filesystem portability mechanics | Accepted design 2026-11-03; not implemented | None. Amends [0009](0009-keep-crates-and-deepen-modules.md) without changing [0010](0010-whole-runtime-cutover.md) |
| [0016](0016-rust-owns-its-data-formats.md) | Rust owns its data formats; the import is the only reader of Node's | Accepted 2026-11-12 | None. Refines [0010](0010-whole-runtime-cutover.md) and replaces the "keep SQLite formats" rule |
| [0017](0017-one-rust-program-serves-the-react-screens.md) | One Rust program serves the React screens | Accepted 2026-11-15 | None. Docker image plus desktop app for Windows, macOS and Linux |
| [0018](0018-secrets-outside-database-and-backups.md) | Secrets stay outside the database and backup archives | Accepted 2026-12-05 by maintainer (D. Chad Lynch) | None. Supersedes the 2026-11-13 GRE-412 plaintext credential ruling in [Node import](../node-import.md#copied-unchanged) |

"No status line; in force" means the record predates status lines and no later
record supersedes it.

## Decisions recorded outside this folder

- [UI and UX target](../product/ui-ux-target.md): accepted 2026-11-02. It is
  the replacement UI contract that ADR 0008 builds against.
- [Desktop rebuild](../desktop-rebuild.md): its parity-first sequencing and
  default-on proposal are superseded by ADRs 0008 to 0010. It remains the
  reference for the `desktop_rebuild` flag and its slices.

## Adding a record

1. Take the next unused number. 0011 to 0014 are reserved, and 0015 to 0018 are taken, so the next is 0019.
2. Start the file with the title, then a `Status:` line with the date and who
   accepted it.
3. Link any record it refines, amends or supersedes, and add a row to the table
   above. Update that record's row in the same PR.
