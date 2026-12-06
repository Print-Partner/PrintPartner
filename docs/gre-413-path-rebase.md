# GRE-413 (`T-34-rebase`): Path rebasing, graph preservation, and import refusals

The one-time Node import (`pp_storage::import`) rewrites stored filesystem
paths into the new Rust-owned installation directory only when ownership and
containment can be proved, preserves the immutable Build/Plan graph and file
contents byte for byte, and fails closed before writing `.pp-rust-owned.json`
([Node import](node-import.md#import)).

## Path-rebasing contract

1. **`projects.local_path` ([Source paths](node-import.md#source-paths)):**
   - **Source with `current_source_revision_id`:** Rebased to
     `<dest>/repos/<snapshot_locator>` for both folder imports and `.tar.gz`
     archive imports, overriding any stale `local_path`.
   - **Revisionless Source under `<source>/repos/...` (folder import):**
     Split on both `/` and `\`, verified segment by segment, and rebased to
     `<dest>/repos/<rel>`.
   - **Revisionless Source outside `<source>/repos` (`Decision::Outside`), or
     any revisionless Source in a `.tar.gz` archive import:** Kept byte for
     byte without rewriting into `<dest>`.
2. **`printer.send_queue` -> `printer_send_queue.artifact_path`
   ([Checkoff and the send queue](node-import.md#checkoff-and-the-send-queue)):**
   - Folder `artifact_path` values under `<source>` (including `exports/...`
     with `/` or `\`) are rebased to `<dest>/...`.
   - External paths (and all paths in `.tar.gz` archive imports, which carry no
     source folder root) stay as stored.
   - `queued` and `sending` entries become `error`, `checkoff_units` is
     preserved in `printer_send_queue`, and the `printer.send_queue` key is
     deleted from `app_settings`.

## Graph and content-hash preservation

- Immutable IDs, `tenant_id` (`default`), `projects`, `source_revisions`,
  `build_profiles`, `plan_revisions` (`snapshot_digest` and `digest_format`),
  `parts`, `required_units`, `plan_revision_parts`,
  `plan_revision_required_units`, `accepted_plates`, `accepted_plate_units`,
  and `print_progress` rows match the source 1-for-1 across both folder and
  `.tar.gz` archive imports ([Verification](node-import.md#verification)).
- Every copied or extracted regular file under `repos/`, `sources/`, and
  `exports/` preserves its source SHA-256 byte for byte.
- `import-report.json` and `.pp-rust-owned.json` are written at the
  destination, `WriterOwner` opens the imported store cleanly at
  `RUST_SCHEMA`, and the source directory or archive remains completely
  untouched.

## Security and integrity refusals

All refusals leave the source unchanged and fail before `.pp-rust-owned.json`
is written ([Refusals](node-import.md#refusals)):

| Failure mode | Folder refusal | Archive refusal |
| --- | --- | --- |
| Missing revision folder or file at locator | `ImportError::MissingRevision` | `ImportError::MissingRevision` |
| Traversal (`../escape`, `..\..\escape`) or drive (`C:\...`, `D:/...`, `C:name`) `snapshot_locator` | `ImportError::SourcePath` | `ImportError::SourcePath` |
| Two Sources mapping to the same repo folder | `ImportError::SourcesShare` | `ImportError::SourcesShare` |
| Symlink inside `repos/` pointing outside source | `ImportError::NotRegular` (`verify::rebase_sources`: `SourceEscapes`) | `ImportError::InvalidArchive` |
| Foreign archive root (`evil/payload.stl`) or traversal entry (`../escape`) | — | `ImportError::InvalidArchive` |
| `printer.send_queue` `artifact_path` escaping installation or drive-relative (`exports/../...`, `exports/C:...`) | `ImportError::Settings` | — |
| Non-`default` `tenant_id` or split tenants | `ImportError::Installation` / `ImportError::SplitTenants` | `ImportError::Installation` / `ImportError::SplitTenants` |

GRE-413 also tightened `verify::below` in `rust/crates/pp-storage/src/import/verify.rs`
so slashless Windows drive-relative locators (`C:escape`) are caught like
`C:\escape`, matching `checkoff::plain` and `archive::checked_entry_path`.

## Verification

```sh
cargo nextest run --locked --manifest-path rust/Cargo.toml --no-tests=fail -E 'test(ticket_t_34_rebase)' --status-level=pass
cargo nextest run --locked --manifest-path rust/Cargo.toml -p pp-storage --lib -E 'test(import::)' --status-level=pass
cargo nextest run --locked --manifest-path rust/Cargo.toml --no-default-features -p pp-storage --lib --status-level=pass
```
