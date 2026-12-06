# STEP part trees (GRE-1007)

occt-import-js 0.0.23 took 417 s and about 2.7 GB to load the 185 MB Trident STEP file, and returned a part tree only 2 levels deep (its bug #60). Print Partner reads the tree from the file's product structure instead, in Rust, in four steps:

1. GRE-1007: [`pp_domain::step_assembly::product_structure`](../rust/crates/pp-domain/src/step_assembly.rs) reads a STEP file and returns its checked product-structure records. Its module docs state the input contract: the ISO 10303-21 forms it accepts, the typed errors it refuses everything else with, and its limits.
2. GRE-1855: [`pp_domain::step_assembly::part_tree`](../rust/crates/pp-domain/src/step_assembly/tree.rs) builds the full nested part tree from those records. See [The part tree](#the-part-tree).
3. GRE-1801: a background worker converts each file once per SHA-256 and caches the tree.
4. GRE-1785: the gateway route and Library's queued, converting, done and failed states.

The reader takes any `Read`, so it needs no webview file access. GRE-1007 adds no Tauri capability or plugin permission.

## The part tree

`part_tree` turns the checked records into a `PartTree`: a list of root `PartNode`s, each with its `product_id`, `name`, `instance` (the occurrence's name, or its id when the name is empty; `null` for a root) and `children`. Both types serialize with serde, field names as written.

- A definition that no occurrence places is a root. Roots come in entity-number order.
- Each occurrence is one child, in entity-number order. A sub-assembly placed twice appears twice, with its whole subtree each time.
- A definition that contains itself, directly or through its children, is refused as `StepError::Cycle { entity }`, whether or not a root reaches it. A file with no `PRODUCT_DEFINITION` is refused as `StepError::NoProducts`.
- The build is iterative. Before each node is created it checks the cancel flag and `TreeLimits::default()`, and refuses with `StepError::TooLarge(Limit::..)`:

| Limit | Default | Variant |
| --- | --- | --- |
| Nodes in the tree | 100,000 | `Nodes` |
| Levels; a root is level 1 | 60 | `Levels` |
| Bytes of every node's product id, name and instance | 32 MiB | `NameBytes` |

60 levels keeps the tree's JSON at 122 nesting levels, under serde_json's limit of 128, so the cached tree reads back. The cycle search before the build visits each definition and occurrence once and checks the cancel flag once per definition.

## Background job and cache (GRE-1801)

`SourceFilesClient::step_conversion` (`rust/crates/pp-storage/src/source_files/step.rs`):

1. Checks the path the same way the thumbnail route does: a plain relative path ending in `.step` or `.stp`, outside the snapshot writer's root entries, reached through real folders only.
2. Looks up the file's job, keyed by revision id and path. A revision never changes.
3. On the first open per path per runtime, queues the file and answers `queued` (even when the hash is already cached on disk, because the worker reads the STEP file once to compute its SHA-256). One worker thread per client takes the queue in order and marks the file `converting`.
4. The worker hashes the file (SHA-256). When `thumbs/sources/step/<sha256>-v1.json` already holds a whole tree for that hash, it performs no STEP conversion. Otherwise it runs `product_structure` then `part_tree`, builds the cached JSON in memory (bounded by `Limits::default()` — 400,000 kept records, 16 MiB kept text — and `TreeLimits::default()` — 100,000 nodes, 60 levels, 32 MiB text), and writes that file through a temporary name, synced before the rename.
5. The worker writes the cache file inside a reader checkout (`readers.read`), then reads it back. `WriterOwner::close` refuses new checkouts and waits for active ones before releasing the data-folder lease: a publish already admitted inside a checkout can finish during shutdown before the lease is released, no new publish starts after shutdown begins, and none runs under the next owner's lease. A file it cannot read back is `CacheUnwritable`, so an entry never loops between converting and done.
6. `StepError` maps to `StepFailure`: `NotStep` -> `NotStep`; `Incomplete | Malformed | Unsupported | InvalidStructure` -> `Malformed`; `NoProducts` -> `NoProducts`; `TooLarge(_)` -> `TooLarge`; `Cycle` -> `Cycle`; `Io(_) | Cancelled` -> `Unreadable`.
7. Later opens answer `Done` with the tree read from that cached file. A failure is kept as `Failed` until the next start, and nothing is cached for it. Concurrent cache repairs recheck job state after reacquiring the lock so missing or damaged cache files enqueue one job.

The same bytes at another path, in another Source, or after a restart reuse the cached file. After a restart, the first open is `Queued` again while the worker hashes the file, then answers from the cache without a conversion.

The cache sits inside `thumbs/sources`, which a full backup leaves out (`archive::SOURCE_THUMBNAIL_CACHE`). The thumbnail prune removes only folders named by a revision id, so it never removes `step`. The cache is regenerable and is not pruned.

## HTTP (GRE-1785)

`GET /api/v1/sources/{id}/step-conversion?path=` (and `/sources/{id}/step-conversion?path=`), `readStepPartTree` in the generated client, behind the same read gate as the file list. It never waits for a conversion.

| Field | Meaning |
| --- | --- |
| `state` | `queued`, `converting`, `done` or `failed` |
| `sha256` | The file's hash, set when `done` |
| `failure` | `not_step`, `malformed`, `no_products`, `too_large`, `cycle`, `unreadable` or `cache_unwritable`, set when `failed` |
| `parts` | When `done`, every node depth first: `name`, `product_id`, `instance` (null at a root) and `depth` (0 at a root). The generated client cannot express a recursive schema, so the nesting is carried by `depth`; the cached file is the nested tree |

A missing or empty `path` is 400 `source_file_path_required`. A path that is not a regular file of the current revision (including STL or missing files) is 404 `source_file_not_found`.

## UI (GRE-1785, GRE-1967)

Library's file list (`web/apps/ui/src/library/SourceFiles.tsx` and the shared `web/apps/ui/src/screen/StepPartTree.tsx`) gives each `.step`/`.stp` file a **Part tree** button. Expanding it calls `readStepPartTree` and polls every second while `queued` or `converting`, then shows the nested tree (`name` and optional `(instance)`), SHA-256 hash prefix, or **Conversion failed.** with the failure reason.

The Build workspace **Machine** tab (`web/apps/ui/src/builds/BuildMachine.tsx`, `GRE-1967`) reuses the same route, query cache, and `StepPartTree` component (with client-side part search across names, product IDs, and instances) to inspect STEP assemblies across the Build's attached Sources alongside authoritative Build progress, without introducing a second Plan or machine lifecycle.

## Not in this change

- GRE-1784: the cache holds the part tree only. Tessellating the STEP geometry into a cached GLB mesh for a 3D view needs a native B-rep tessellator (OCCT).
