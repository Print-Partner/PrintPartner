# GRE-1960 / GRE-2060: Read-only Source discovery & provenance MCP tools

`pp-api/src/mcp/source_discovery.rs` and `pp-storage/src/read_model/history/sources.rs` implement `list_sources`, `get_source_inventory`, `search_source_files`, `read_source_file`, `inspect_repo_tree`, `get_source_docs`, `compare_source_revisions`, and `audit_source_provenance` over one `ReadClient` (`SettingsClient::read` + `crate::write::authorize`) path with `SourceFilesystemPolicy`.

- `read_source_file`: rejects traversal, absolute/colon/backslash paths, and symlinks via `pp_os::Dir` nofollow, refuses binaries (`binary_file_refused`), bounds reads to 100 KiB, and tags responses with an untrusted banner.
- `get_source_docs`: budgets `advisor_notes`, `synced_docs` (`.md` + cached PDF `.txt`/`.chunks.json`), and local `README.md` to 12,000 bytes.
- `compare_source_revisions` / `audit_source_provenance`: SHA-256 hashes revision snapshots (<= 256 MiB/file, 512 MiB total) for `added`/`changed`/`removed`/`renamed`, and inspects license files and README author signals.
