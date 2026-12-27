# GRE-477: Build Recipe and Planning Edit MCP Tools

## Slice A (`GRE-2077`, Storage Primitives)

`pp-storage/src/build_graph/mcp/planning_ops.rs` implements transactional resolution and checklist storage operations behind `BuildCommand::Mcp`:

- `propose_resolve_build_differences` (`mcp_resolve_differences`): validates `plan_id`, `group_id`, `resolution`, and `rationale`, checks the tenant-owned planning brief (`build_planning.v1.<plan_id>`), records the resolution in the brief, and logs an `applied_action` entry in `plan_decisions`.
- `propose_add_build_checklist_items` (`mcp_add_checklist_items`): validates `plan_id` and `items` (capped at `MAX_CHECKLIST_ITEMS_PER_REQUEST = 50`), deduplicates items against the stored planning brief, persists the updated checklist, and logs an `applied_action` entry in `plan_decisions`.
- `decision_fingerprint` and `is_dismissed_fingerprint` enforce per-plan dismissal blocking over the latest 80 `plan_decisions` rows.

## Slice B1 (`GRE-2085`, MCP Adapters)

[`recipe_edits.rs`](../rust/crates/pp-api/src/mcp/recipe_edits.rs), wired through [`mcp.rs`](../rust/crates/pp-api/src/mcp.rs) and [`pending_actions.rs`](../rust/crates/pp-api/src/mcp/pending_actions.rs), exposes five confirmation-gated write tools over `ProductMcp` without altering `catalog.json` or `pp-storage`:

- `propose_resolve_build_differences` `{ plan_id, group_id, resolution, rationale, custom_resolution? }`: runs a read-only planning check, stages the proposal in `pending_actions`, and applies via `BuildCommand::Mcp` on `confirm_apply`.
- `propose_add_build_checklist_items` `{ plan_id, items }`: verifies the tenant-owned brief and item count cap at propose time, stages `{ plan_id, items }`, and applies via `BuildCommand::Mcp` on `confirm_apply`.
- `apply_stack_preset` `{ plan_id, preset_id }`: verifies plan ownership, loads `kit_catalogs` via `BuildGraphClient::mcp_addon_documents()`, resolves `preset_id` with `resolve_stack_preset_id`, evaluates stack compatibility with `conflicts_for_stack`, blocks dismissed fingerprints (`user_dismissed`), stages `{ preset_id, base_tag?, base_branch?, suggested_excludes? }`, and applies atomically via `BuildGraphClient::apply_stack_preset` on `confirm_apply` (attaching a `start_sync` `follow_up_action` when `needs_sync` is true).
- `set_base` `{ plan_id, source_name, tag?, branch? }`: verifies plan ownership, resolves `source_name` against tenant sources, refuses unsynced sources unless a `tag`/`branch` pin changes the ref (`synced: false`), blocks dismissed fingerprints (`user_dismissed`), and on `confirm_apply` re-checks ownership, updates the source ref when specified, verifies sync readiness, applies `BuildCommand::SetBase`, and logs `applied_action` in `plan_decisions`.
- `remove_layer` `{ plan_id, layer_id }`: verifies plan ownership, blocks dismissed fingerprints (`user_dismissed`), stages `{ layer_id }`, and on `confirm_apply` detaches the layer via `BuildCommand::Detach`, reloads layers via `BuildCommand::ListLayers`, and logs `applied_action` in `plan_decisions`.

## Slice B2 (`GRE-2086`, MCP Adapters)

[`recipe_replay.rs`](../rust/crates/pp-api/src/mcp/recipe_replay.rs) completes `GRE-477` Rust MCP parity on `ProductMcp` over existing `ManifestOptionsCommand` and recipe handlers:

- `update_kit_selections` `{ plan_id, selections }`: parses selection syntax, validates against `ManifestOptionsCommand::ReadBuilder` `merged_option_groups` (`pick_one` non-empty and group `max`), blocks dismissed fingerprints, stages `{ selections }`, and atomically merges into `kit_manifest_<id>` via `ManifestOptionsCommand::ReadKit` / `SaveKit` on `confirm_apply` while logging `applied_action` in `plan_decisions`.
- `propose_exclude_replaced_parts` `{ plan_id, excludes, rationale? }`: verifies plan ownership, validates non-empty string excludes, blocks dismissed fingerprints, stages `{ excludes }`, and deduplicates/merges into `kit_manifest_<id>.exclude` on `confirm_apply` while logging `applied_action` in `plan_decisions`.
- `apply_build_recipe` `{ plan_id, source_plan_id? }`: verifies target plan ownership, derives the source recipe via `analysis_reads::build_recipe_sync` and catalog presets, emits ordered replay steps (`apply_stack_preset`, `set_base`, `add_addon`, `update_kit_selections`), blocks dismissed fingerprints, rejects `start_recompute` steps on `confirm_apply`, executes each step in sequence (halting with `completed_steps` on failure and propagating `needs_sync`), and logs `applied_action` in `plan_decisions`.

## Applying Source and recipe proposals

MCP callers use an API key to stage an action. A signed-in browser can apply that action from the proposals panel. A recipe that stops after a step has committed lists its completed steps and requires review before another proposal. Kit edits refuse the save if another edit changed the kit after it was read.

Call `start_sync` with `source_id`, `source_name`, or `project_ids` to stage a Source sync. The job starts after Apply. A `start_sync` follow-up from Set Base or a preset contains arguments for staging that next proposal. A newly staged branch-only `set_source_git_ref` proposal shows that it clears the tag.

## Remaining Cutover Gate

- **Node cutover (`GRE-1682`)**: Node handlers remain untouched until Rust parity and cutover criteria are complete.
