# GRE-1968 / GRE-2066 / GRE-2074: Source mutation MCP tools

`pp-api/src/mcp/source_mutations.rs` implements the Source category, naming, and Source catalog mutation MCP tools over `ReadClient::source_list`, `CatalogKeyAccess` (`SourceCatalogClient`), and `BuildGraphClient`, keeping all writes gated behind `pending_actions` and `confirm_apply`:

## Slice 1 (GRE-2066): Categories and naming

- `list_source_categories` `{}` (read-only): returns `separator`, `note`, flat `categories` with direct and subtree Source counts, nested `tree`, and `uncategorized_sources`.
- `preview_source_naming` `{ paths, source_id?, profile? }` (read-only): previews inferred `role`, `quantity`, `part_slug`, and `filename` for up to 200 paths without modifying settings or Sources. Uses `profile` merged over global defaults, else `source_id` settings (falling back to global defaults when missing or unowned), else global defaults.
- `propose_set_source_category` `{ source_id? | source_name?, category }` -> `confirm_apply`: stages filing a Library Source under an existing category path, or clearing its category with `""` (`unchanged` when already filed there). Confirmation updates `projects.metadata_json` via `CatalogRequest::UpdateCatalogSource`.
- `propose_create_source_category` `{ path? | name?, parent? }` -> `confirm_apply`: stages adding a category path (creating missing ancestors up to depth 8 / 9 segments) and reports `resulting_categories`. Confirmation saves `source_categories` via `CatalogRequest::SaveCategories`.
- `propose_rename_source_category` `{ path, new_name?, new_parent? }` -> `confirm_apply`: stages renaming or reparenting a category subtree (`""` for `new_parent` promotes to top level). Confirmation atomically updates `source_categories` and moves affected subcategories and Sources in one transaction.
- `propose_delete_source_category` `{ path, reassign_to? }` -> `confirm_apply`: stages deleting a category subtree (refusing to delete the last category), moving filed Sources to `reassign_to`, the surviving parent, or Uncategorised.
- `propose_update_source_naming` `{ source_id? | source_name?, use_defaults?, profile? }` -> `confirm_apply`: stages restoring global naming defaults (`use_defaults: true`) or applying a validated merged `NamingProfile` override via `CatalogRequest::SaveNaming`.

## Slice 2a (GRE-2074): Source catalog mutations and mapping

- `propose_add_source` `{ name, url?, source_kind?, tag?, branch?, role?, plan_id?, rationale? }` -> `confirm_apply`: stages creating a Library Source after validating `source_kind` (`github`, `printables`, `makerworld`, `local`), URL host rules, and duplicate folded name or repository keys (`local_path` is refused). Confirmation rechecks duplicates and creates the Source via `CatalogRequest::CreateCatalogSource`.
- `propose_update_source` `{ source_id? | source_name?, patch }` -> `confirm_apply`: stages updating `name`, `url`, `branch`, `tag` (`null` clears), `source_kind`, `source_type`, `role`, `metadata`, or `metadata_version` on an existing Source. Confirmation applies `CatalogRequest::UpdateCatalogSource` and returns `source` and `previous_source`.
- `set_source_git_ref` `{ source_id? | source_name?, tag?, branch?, plan_id? }` -> `confirm_apply`: stages updating a Source's Git `tag` and/or `branch` (at least one required). Confirmation applies `CatalogRequest::UpdateCatalogSource` and returns `needs_sync: true`.
- `propose_source_mapping` `{ source_id? | source_name?, category, option_groups?, plan_id?, rationale? }` -> `confirm_apply`: stages setting a Source's `metadata.category` and optional `kit_manifest_<plan_id>.selections` overrides. Non-empty `option_groups` require an owned `plan_id` and validate against observed option groups at both propose and confirm time.

## Slice 2b (`GRE-2087`): Source file uploads

- `propose_import_source_files` `{ source_id, archive_base64? | files? }` -> `confirm_apply`: validates inline base64 ZIP or file lists (up to `64 MiB` decoded, rejecting unsafe relative paths, duplicate paths, missing Sources, and missing/closing `SourceUploads`), stages in `pending_actions` with `plan_id: 0` without touching disk on propose, and streams confirmed uploads once through `pp-core`'s shared `SourceUploads` (`SourceUploadService`), completing 86/86 Rust MCP catalog coverage.
