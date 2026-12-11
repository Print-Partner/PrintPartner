# Source cover, categories, and naming storage and services (GRE-2057)

> **Retired gates:** RET-04 removed the `desktop_rebuild` Cargo feature and the `PP_DESKTOP_REBUILD` switch (GRE-2204, GRE-2209, GRE-2219). This page records the slice as it shipped. Every `desktop_rebuild` or `PP_DESKTOP_REBUILD` condition below now always holds, and the flag-off behavior it describes no longer exists.

GRE-2057 (Slice 1 of GRE-427) implements Source cover lookup and caching in `pp-storage` and Source cover resolution in `pp-services`, and consolidates import-rule, category-path, and JavaScript whitespace normalization across `pp-storage`.

Slice 2 wires `pp-api`, `pp-core`, and `pp-gateway` (`POST /sources/bulk-category`, `GET /sources/{id}/cover`, `GET /sources/maintenance`, outbound HTTP fetching, and `ownership-manifest.json`).

## Storage and service ownership

- `pp_storage::catalog::cover::SourceCoversClient` (`desktop_rebuild`) checks credentials with `write::authorize` inside one `SettingsClient::read` transaction and returns `CoverSource` or `SourceCoverError::NotFound`.
- `SourceCoversClient::read_cached` and `write_cached` manage `<data>/covers/source_<id>.img` and `source_<id>.meta.json` using `cache_key = sha256(url|last_synced_at|metadata_json)[..16]`. Cache access traverses `<data>/covers` without following symlinks via `pp_os::Dir`, and writes replace targets through synced temporary files.
- `pp_services::catalog` resolves ordered `CoverCandidate` entries (`Metadata`, `GithubOpenGraph`, `RepoFile`, and `PageRefetch`), scans repository READMEs and cover directories without following symlinks, parses `og:image` tags, and detects image media types.
- Failed `SaveNaming`, category, and metadata writes in `pp_storage::catalog` roll back inside SQLite transactions and leave published `source_revisions` unchanged.
- `pp_storage::catalog` and `pp_storage::read_model::views::js_trim` own import-rule, category-path, and JavaScript whitespace normalization, and `pp_storage::import::sources` shares those helpers.
