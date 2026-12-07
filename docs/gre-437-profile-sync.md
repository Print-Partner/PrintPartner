# GRE-437 profile sync

Rust-only mode watches slicer profile folders, stores what it finds, and
serves it, replacing Node's `profile-sync*.ts` and `routes/profile-library.ts`.
`pp-services` `profile_sync::manager` watches, `pp-storage`
`profiles::ProfilesClient` stores, `pp-api` `profile_sync` serves, and
`pp-core` `profile_sync` starts and stops them.

## Roots and watching

Roots are the enabled `slicer_instances` rows with a known dialect and a
watch path. With no rows, each slicer uses the desktop setting
`slicer_*_dir`, else `SLICER_*_DIR`, else `/slicer-profiles/<slicer>` when it
exists (Unix). An invalid path drops only its own root. A tenant watches at
most 16 roots; a folder listed twice is watched once. Each root has one
200 ms polling thread, so changes are stored within 5 seconds. The roots are
reread every 2 seconds; a dropped root's thread is joined, a new root is
rescanned in full. A malformed or unreadable file is logged and changes
nothing.

## Storage rules

- Upsert by `(tenant_id, name)` as Node did. Rows without `source_path`
  (starter or imported profiles) are never overwritten or deleted.
- A deleted file deletes its synced row, and a rescan deletes synced rows
  under the root whose file is gone. Node never deleted them.
- Upserts run before removals, so a renamed file keeps its row id.

## HTTP

`GET /profile-library` and `/api/v1/profile-library` answer
`{"profiles": [...]}` with Node's fields, sorted by name ignoring case.
`GET /ws/profile-sync` sends `{"kind","slicer","name","version"}` per stored
change to that installation's sockets. Both use the Accepted Plan gate; a
refused credential gets 401 before the upgrade. Every 15 seconds the server
pings and rereads the credential (revoked: close 1008). A socket 256 frames
behind or stalled past the heartbeat closes with 1013.

`profile_sync_transition` (pp-core) needs the measured release manifest
(`just ci --only web-assets`).
