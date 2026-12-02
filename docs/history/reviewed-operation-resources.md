# Reviewed operation resource sets (historical archive)

Historical archive preserved under `GRE-1115` (`RET-02`) before removing the
compatibility ownership manifest and gateway proxy code.

- **Provenance:** `rust/crates/pp-gateway/ownership-manifest.json`
  (`pp-ownership-manifest-v2`) and
  `web/apps/server/src/data/source-sync-ownership.json`
- **Counts:** 82 reviewed operations, 347 unresolved operations, 31 distinct SQLite tables, 9 distinct file families, 8 Node-owned operations (69 participant IDs), 10 `live_formats` entries
- **Status:** Static historical archive; generator script retired under `GRE-1115` after verifying parity against the live manifests.

## Reviewed operations (82)

| # | Operation | Source | Tables | Files |
| --- | --- | --- | --- | --- |
| 1 | `source.sync` | `source-sync-ownership.json` | `app_events`, `app_settings`, `build_profiles`, `projects`, `source_docs`, `source_revisions` | `source-covers`, `source-workspace` |
| 2 | `tool.read_source_file` | `ownership-manifest.json` | `projects`, `source_docs` | `source-workspace` |
| 3 | `tool.list_sources` | `ownership-manifest.json` | `app_settings`, `projects`, `source_docs` | `source-workspace` |
| 4 | `tool.list_source_categories` | `ownership-manifest.json` | `app_settings`, `projects`, `source_docs` | `source-workspace` |
| 5 | `tool.search_source_files` | `ownership-manifest.json` | `projects`, `source_docs` | `source-workspace` |
| 6 | `tool.preview_source_naming` | `ownership-manifest.json` | `app_settings`, `projects` | — |
| 7 | `tool.get_workflow_help` | `ownership-manifest.json` | — | — |
| 8 | `tool.web_search` | `ownership-manifest.json` | — | — |
| 9 | `tool.fetch_web_page` | `ownership-manifest.json` | — | — |
| 10 | `tool.get_plan_decisions` | `ownership-manifest.json` | `build_profiles`, `plan_decisions` | — |
| 11 | `tool.list_plans` | `ownership-manifest.json` | `app_settings`, `build_profiles`, `parts`, `plan_accepted_input_sets`, `plan_revision_input_sets`, `plan_revision_inputs`, `profile_layers`, `projects`, `source_revisions` | `source-workspace` |
| 12 | `tool.check_hardware_interfaces` | `ownership-manifest.json` | — | — |
| 13 | `tool.propose_add_custom_filament` | `ownership-manifest.json` | — | — |
| 14 | `tool.propose_create_build` | `ownership-manifest.json` | — | — |
| 15 | `tool.propose_create_source_category` | `ownership-manifest.json` | `app_settings`, `build_profiles`, `plan_decisions` | — |
| 16 | `tool.propose_rename_source_category` | `ownership-manifest.json` | `app_settings`, `build_profiles`, `plan_decisions`, `projects`, `source_docs` | `source-workspace` |
| 17 | `tool.propose_delete_source_category` | `ownership-manifest.json` | `app_settings`, `build_profiles`, `plan_decisions`, `projects`, `source_docs` | `source-workspace` |
| 18 | `tool.propose_set_source_category` | `ownership-manifest.json` | `app_settings`, `build_profiles`, `plan_decisions`, `projects`, `source_docs` | `source-workspace` |
| 19 | `tool.propose_update_source` | `ownership-manifest.json` | `projects`, `source_docs` | `source-workspace` |
| 20 | `tool.propose_update_source_naming` | `ownership-manifest.json` | `app_settings`, `projects`, `source_docs` | `source-workspace` |
| 21 | `tool.propose_import_source_files` | `ownership-manifest.json` | `projects`, `source_docs` | `source-workspace` |
| 22 | `tool.propose_set_plan_progress` | `ownership-manifest.json` | `build_profiles`, `parts`, `plan_accepted_input_sets`, `plan_revision_input_sets`, `plan_revision_inputs`, `plan_revision_parts`, `plan_revision_required_unit_sets`, `plan_revision_required_units`, `plan_revisions`, `print_progress`, `projects`, `required_units`, `source_revisions` | `source-workspace` |
| 23 | `tool.propose_set_plan_assembly` | `ownership-manifest.json` | `build_profiles`, `parts`, `plan_accepted_input_sets`, `plan_revision_input_sets`, `plan_revision_inputs`, `plan_revision_parts`, `plan_revision_required_unit_sets`, `plan_revision_required_units`, `plan_revisions`, `print_progress`, `projects`, `required_units`, `source_revisions` | `source-workspace` |
| 24 | `tool.propose_verify_printer_checkoff` | `ownership-manifest.json` | `app_settings` | — |
| 25 | `tool.get_plan_checkoff` | `ownership-manifest.json` | `build_profiles`, `parts`, `plan_accepted_input_sets`, `plan_revision_input_sets`, `plan_revision_inputs`, `plan_revision_parts`, `plan_revision_required_unit_sets`, `plan_revision_required_units`, `plan_revisions`, `print_progress`, `projects`, `required_units`, `source_revisions` | `source-workspace` |
| 26 | `tool.get_remaining` | `ownership-manifest.json` | `build_profiles`, `parts`, `plan_accepted_input_sets`, `plan_revision_input_sets`, `plan_revision_inputs`, `plan_revision_parts`, `plan_revision_required_unit_sets`, `plan_revision_required_units`, `plan_revisions`, `print_progress`, `projects`, `required_units`, `source_revisions` | `source-workspace` |
| 27 | `tool.get_plan_review` | `ownership-manifest.json` | `app_settings`, `build_profiles`, `parts`, `plan_accepted_input_sets`, `plan_revision_input_sets`, `plan_revision_inputs`, `plan_revision_parts`, `plan_revision_required_unit_sets`, `plan_revision_required_units`, `plan_revisions`, `print_progress`, `projects`, `required_units`, `source_revisions` | `accepted-thumbnails`, `custom-filaments`, `filament-catalog`, `source-workspace` |
| 28 | `tool.find_filament_matches` | `ownership-manifest.json` | — | `filament-catalog` |
| 29 | `tool.search_plan_parts` | `ownership-manifest.json` | `build_profiles`, `parts` | — |
| 30 | `tool.get_interaction_graph` | `ownership-manifest.json` | — | `assistant-domain`, `kit-catalog` |
| 31 | `tool.check_stack_compatibility` | `ownership-manifest.json` | `build_profiles`, `profile_layers`, `projects` | `assistant-domain`, `kit-catalog`, `source-workspace` |
| 32 | `tool.list_example_builds` | `ownership-manifest.json` | `app_settings`, `build_profiles`, `parts`, `plan_accepted_input_sets`, `plan_revision_input_sets`, `plan_revision_inputs`, `profile_layers`, `projects`, `source_revisions` | `kit-catalog`, `source-workspace` |
| 33 | `tool.get_print_stats` | `ownership-manifest.json` | `app_settings`, `build_profiles`, `parts`, `plan_accepted_input_sets`, `plan_revision_input_sets`, `plan_revision_inputs`, `plan_revision_parts`, `plan_revision_required_unit_sets`, `plan_revision_required_units`, `plan_revisions`, `print_jobs`, `print_progress`, `profile_layers`, `projects`, `required_units`, `source_revisions` | `source-workspace` |
| 34 | `tool.get_printer_checkoff` | `ownership-manifest.json` | `app_settings` | — |
| 35 | `tool.propose_import_3mf_checkoff` | `ownership-manifest.json` | `build_profiles`, `parts`, `plan_accepted_input_sets`, `plan_revision_input_sets`, `plan_revision_inputs`, `plan_revision_parts`, `plan_revision_required_unit_sets`, `plan_revision_required_units`, `plan_revisions`, `print_progress`, `projects`, `required_units`, `source_docs`, `source_revisions` | `source-workspace` |
| 36 | `tool.get_job_status` | `ownership-manifest.json` | — | — |
| 37 | `tool.ui_highlight_part` | `ownership-manifest.json` | `build_profiles` | — |
| 38 | `tool.list_plan_snapshots` | `ownership-manifest.json` | `build_profiles`, `plan_snapshots` | — |
| 39 | `tool.ui_navigate` | `ownership-manifest.json` | `build_profiles` | — |
| 40 | `tool.ui_open_source` | `ownership-manifest.json` | `build_profiles`, `projects`, `source_docs` | `source-workspace` |
| 41 | `tool.ui_open_docs` | `ownership-manifest.json` | `build_profiles`, `projects`, `source_docs` | `source-workspace` |
| 42 | `tool.ui_focus_kit_option` | `ownership-manifest.json` | `build_profiles`, `projects`, `source_docs` | `source-workspace` |
| 43 | `tool.ui_focus_stl_search` | `ownership-manifest.json` | `build_profiles` | — |
| 44 | `tool.get_source_docs` | `ownership-manifest.json` | `app_settings`, `projects`, `source_docs`, `source_notes`, `source_revisions` | `source-workspace` |
| 45 | `tool.get_source_inventory` | `ownership-manifest.json` | `app_settings`, `projects`, `source_docs`, `source_notes`, `source_revisions` | `source-workspace` |
| 46 | `tool.compare_source_revisions` | `ownership-manifest.json` | `projects`, `source_docs`, `source_revisions` | `source-workspace` |
| 47 | `tool.audit_source_provenance` | `ownership-manifest.json` | `projects`, `source_docs`, `source_revisions` | `source-workspace` |
| 48 | `tool.analyze_stl_mesh` | `ownership-manifest.json` | `projects`, `source_docs` | `source-workspace` |
| 49 | `tool.get_kit_catalog` | `ownership-manifest.json` | — | `kit-catalog` |
| 50 | `tool.analyze_build_request` | `ownership-manifest.json` | — | `kit-catalog` |
| 51 | `tool.get_build_recipe` | `ownership-manifest.json` | `app_settings`, `build_profiles`, `plan_decisions`, `profile_layers`, `projects`, `source_docs` | `kit-catalog`, `source-workspace` |
| 52 | `tool.get_build_workflow` | `ownership-manifest.json` | `accepted_plate_heads`, `accepted_plate_revisions`, `accepted_plate_units`, `accepted_plates`, `app_settings`, `build_profiles`, `parts`, `plan_accepted_input_sets`, `plan_draft_inputs`, `plan_draft_parts`, `plan_draft_required_unit_assignments`, `plan_draft_required_unit_decisions`, `plan_draft_required_unit_reconciliations`, `plan_drafts`, `plan_revision_input_sets`, `plan_revision_inputs`, `plan_revision_parts`, `plan_revision_required_unit_sets`, `plan_revision_required_units`, `plan_revisions`, `print_progress`, `profile_layers`, `projects`, `required_units`, `source_revisions` | `source-workspace` |
| 53 | `tool.compare_plans` | `ownership-manifest.json` | `app_settings`, `build_profiles`, `plan_decisions`, `profile_layers`, `projects`, `source_docs` | `kit-catalog`, `source-workspace` |
| 54 | `tool.get_plan_snapshot` | `ownership-manifest.json` | `app_settings`, `build_profiles`, `parts`, `plan_accepted_input_sets`, `plan_revision_input_sets`, `plan_revision_inputs`, `profile_layers`, `projects`, `source_revisions` | `kit-catalog`, `source-workspace` |
| 55 | `tool.get_plan_option_groups` | `ownership-manifest.json` | `app_settings`, `build_profiles`, `profile_layers`, `projects` | `community-manifests`, `path-hints`, `source-workspace` |
| 56 | `tool.get_build_planning_state` | `ownership-manifest.json` | `app_settings`, `build_profiles`, `plan_draft_inputs`, `plan_draft_parts`, `plan_draft_required_unit_assignments`, `plan_draft_required_unit_decisions`, `plan_draft_required_unit_reconciliations`, `plan_drafts`, `projects`, `source_docs` | `source-workspace` |
| 57 | `tool.list_build_differences` | `ownership-manifest.json` | `app_settings`, `projects`, `source_docs` | `source-workspace` |
| 58 | `tool.get_plan_draft` | `ownership-manifest.json` | `app_settings`, `build_profiles`, `plan_draft_inputs`, `plan_draft_parts`, `plan_draft_required_unit_assignments`, `plan_draft_required_unit_decisions`, `plan_draft_required_unit_reconciliations`, `plan_drafts`, `projects`, `source_docs` | `source-workspace` |
| 59 | `tool.propose_update_build_brief` | `ownership-manifest.json` | `app_settings` | — |
| 60 | `tool.propose_resolve_build_differences` | `ownership-manifest.json` | `app_settings` | — |
| 61 | `tool.propose_set_build_source_roles` | `ownership-manifest.json` | `app_settings` | — |
| 62 | `tool.propose_rebuild_plan` | `ownership-manifest.json` | `app_settings` | — |
| 63 | `tool.propose_apply_plan_draft` | `ownership-manifest.json` | `app_settings` | — |
| 64 | `tool.propose_assign_role_filament` | `ownership-manifest.json` | `app_settings`, `build_profiles` | — |
| 65 | `tool.propose_restore_snapshot` | `ownership-manifest.json` | `build_profiles`, `plan_decisions`, `plan_snapshots` | — |
| 66 | `tool.propose_exclude_replaced_parts` | `ownership-manifest.json` | `build_profiles`, `plan_decisions` | — |
| 67 | `tool.create_plan_snapshot` | `ownership-manifest.json` | `build_profiles`, `plan_decisions` | — |
| 68 | `tool.duplicate_plan` | `ownership-manifest.json` | `build_profiles`, `plan_decisions` | — |
| 69 | `tool.remove_layer` | `ownership-manifest.json` | `build_profiles`, `plan_decisions` | — |
| 70 | `tool.set_base` | `ownership-manifest.json` | `build_profiles`, `plan_decisions`, `projects`, `source_docs` | `source-workspace` |
| 71 | `tool.set_source_git_ref` | `ownership-manifest.json` | `build_profiles`, `plan_decisions`, `projects`, `source_docs` | `source-workspace` |
| 72 | `tool.add_addon` | `ownership-manifest.json` | `build_profiles`, `plan_decisions`, `profile_layers`, `projects`, `source_docs` | `assistant-domain`, `kit-catalog`, `source-workspace` |
| 73 | `tool.update_kit_selections` | `ownership-manifest.json` | `build_profiles`, `plan_decisions`, `profile_layers`, `projects` | `path-hints`, `source-workspace` |
| 74 | `tool.apply_stack_preset` | `ownership-manifest.json` | `build_profiles`, `plan_decisions` | `assistant-domain`, `kit-catalog` |
| 75 | `tool.propose_add_build_checklist_items` | `ownership-manifest.json` | `app_settings` | — |
| 76 | `tool.propose_source_mapping` | `ownership-manifest.json` | `build_profiles`, `plan_decisions`, `profile_layers`, `projects`, `source_docs` | `path-hints`, `source-workspace` |
| 77 | `tool.propose_edit_plan_draft_parts` | `ownership-manifest.json` | `app_settings`, `build_profiles`, `plan_draft_inputs`, `plan_draft_parts`, `plan_draft_required_unit_assignments`, `plan_draft_required_unit_decisions`, `plan_draft_required_unit_reconciliations`, `plan_drafts` | — |
| 78 | `tool.archive_plan` | `ownership-manifest.json` | `build_profiles`, `parts`, `plan_accepted_input_sets`, `plan_decisions`, `plan_revision_input_sets`, `plan_revision_inputs`, `plan_revision_parts`, `plan_revision_required_unit_sets`, `plan_revision_required_units`, `plan_revisions`, `print_progress`, `projects`, `required_units`, `source_revisions` | `source-workspace` |
| 79 | `tool.import_guide_notes` | `ownership-manifest.json` | `build_profiles`, `plan_decisions`, `projects`, `source_docs` | `source-workspace` |
| 80 | `tool.propose_add_source` | `ownership-manifest.json` | `build_profiles`, `plan_decisions`, `projects`, `source_docs` | `source-workspace` |
| 81 | `tool.audit_build_coverage` | `ownership-manifest.json` | `app_settings`, `build_profiles`, `plan_draft_inputs`, `plan_draft_parts`, `plan_draft_required_unit_assignments`, `plan_draft_required_unit_decisions`, `plan_draft_required_unit_reconciliations`, `plan_drafts` | — |
| 82 | `tool.suggest_source_contributions` | `ownership-manifest.json` | `app_settings`, `projects`, `source_docs` | `kit-catalog`, `source-workspace` |

## Node-owned operations in manifest (8)

| Operation | Owner | Count | Participants |
| --- | --- | --- | --- |
| `source.sync` | `node` | 33 | `http.POST /jobs/check-source-updates`, `http.POST /jobs/extract-source-docs`, `http.POST /jobs/import-scan`, `http.POST /jobs/sync`, `http.POST /api/v1/jobs/check-source-updates`, `http.POST /api/v1/jobs/extract-source-docs`, `http.POST /api/v1/jobs/import-scan`, `http.POST /api/v1/jobs/sync`, `http.POST /sources`, `http.POST /api/v1/sources`, `http.POST /assistant/actions/apply`, `http.POST /api/v1/assistant/actions/apply`, `http.PUT /sources/:id/repo-manifest`, `http.PUT /api/v1/sources/:id/repo-manifest`, `http.POST /sources/:id/upload-zip`, `http.POST /api/v1/sources/:id/upload-zip`, `http.POST /sources/:id/upload-files`, `http.POST /api/v1/sources/:id/upload-files`, `http.GET /sources/:id/docs`, `http.GET /api/v1/sources/:id/docs`, `http.GET /sources/:id/docs/*`, `http.GET /api/v1/sources/:id/docs/*`, `http.GET /sources/:id/cover`, `http.GET /api/v1/sources/:id/cover`, `assistant.propose_import_source_files`, `mcp.start_sync`, `job.check-source-updates`, `job.extract-source-docs`, `job.import-scan`, `job.sync`, `startup.startSourceWatcher`, `worker.startSourceWatcher`, `migration.migrateLegacySourceManifestOverridesForTenant` |
| `profile.sync` | `node` | 2 | `http.GET /ws/profile-sync`, `worker.startManagedProfileSync` |
| `export.accepted-plate-3mf` | `node` | 5 | `http.POST /jobs/export-accepted-plate-3mf`, `http.POST /api/v1/jobs/export-accepted-plate-3mf`, `http.POST /slicer-instances/:id/open-accepted-plates`, `http.POST /api/v1/slicer-instances/:id/open-accepted-plates`, `job.export-accepted-plate-3mf` |
| `export.checklist-html` | `node` | 3 | `http.POST /jobs/export-checklist-html`, `http.POST /api/v1/jobs/export-checklist-html`, `job.export-checklist-html` |
| `export.direct-3mf` | `node` | 3 | `http.POST /jobs/export-direct-3mf`, `http.POST /api/v1/jobs/export-direct-3mf`, `job.export-direct-3mf` |
| `export.kit-bundle` | `node` | 3 | `http.POST /jobs/export-kit-bundle`, `http.POST /api/v1/jobs/export-kit-bundle`, `job.export-kit-bundle` |
| `export.stl-pack` | `node` | 3 | `http.POST /jobs/export-stl-pack`, `http.POST /api/v1/jobs/export-stl-pack`, `job.export-stl-pack` |
| `printer.send-queue` | `node` | 17 | `http.GET /printer-send-queue`, `http.GET /api/v1/printer-send-queue`, `http.POST /printer-send-queue`, `http.POST /api/v1/printer-send-queue`, `http.POST /printer-send-queue/:id/dispatch`, `http.POST /api/v1/printer-send-queue/:id/dispatch`, `http.POST /printer-send-queue/drain`, `http.POST /api/v1/printer-send-queue/drain`, `http.DELETE /printer-send-queue/:id`, `http.DELETE /api/v1/printer-send-queue/:id`, `http.POST /jobs/printer-upload`, `http.POST /api/v1/jobs/printer-upload`, `job.printer-upload`, `reconcile.reconcilePrinterSendsAfterProcessStart`, `reconcile.reconcileMissingPrinterUploadJob`, `shutdown.interruptPrinterUploadsOnShutdown`, `migration.migrateLegacySelfHostExports` |

## Live formats in manifest (10)

| Format | Node reads | Rust writes |
| --- | --- | --- |
| `sqlite-schema` | `34` | `35` |
| `source-revision-workspace` | `1` | `1` |
| `source-covers` | `1` | `1` |
| `kit-catalog` | `1` | `none` |
| `path-hints` | `1` | `none` |
| `community-manifests` | `1` | `none` |
| `accepted-thumbnails` | `3` | `none` |
| `custom-filaments` | `1` | `1` |
| `filament-catalog` | `1` | `none` |
| `assistant-domain` | `1` | `none` |
