# Global STL naming defaults HTTP

> **Retired gates:** RET-04 removed the `desktop_rebuild` Cargo feature and the `PP_DESKTOP_REBUILD` switch (GRE-2204, GRE-2209, GRE-2219). This page records the slice as it shipped. Every `desktop_rebuild` or `PP_DESKTOP_REBUILD` condition below now always holds, and the flag-off behavior it describes no longer exists.

With the default-off `desktop_rebuild` feature compiled, these routes are mounted
at the root and `/api/v1` only when the stored `PP_DESKTOP_REBUILD` value is
exactly `1` or `true`. Otherwise they answer 404 and do not open the catalog.
Source location stays unregistered. Sync is `POST /api/v1/jobs/sync`. Loose-file and ZIP upload are
`POST /sources/{id}/upload-files` and `POST /sources/{id}/upload-zip` (see [Source uploads](source-uploads.md)). The generated client names the ZIP route `uploadSourceZip`: no request DTO, and the 202 body is `SourceUploadAccepted` (`{job_id}`). The desktop gateway does not mount
this router.

| Method | Path | Catalog request |
| --- | --- | --- |
| GET | `/settings/stl-naming` | `GetGlobalNaming` |
| PUT | `/settings/stl-naming` | `SaveGlobalNaming` |

`GET` and successful `PUT` responses wrap storage's bare `NamingProfile` as
`{ "profile": <NamingProfile> }` to match Node. Storage remains the authority
for defaults when nothing is stored and for validation on save.

`PUT` takes Node's body shape `{ "profile"?: <NamingProfile> }`. Missing or null
`profile` becomes the default profile. A refused write leaves the previous
global profile and DB bytes unchanged. Source naming overrides keep precedence
over a later global save until the Source returns to `use_defaults`.

| Refusal | Status | Detail |
| --- | --- | --- |
| Non-object body / non-object `profile` | 400 | `Invalid JSON body` |
| Invalid profile (blank label, empty roles, …) | 400 | Exact storage `CatalogFailure::Input` string |

`docs/gre-808-catalog-http.md`, `docs/gre-809-catalog-http.md`, and
`docs/desktop-rebuild.md` are left unchanged.

```sh
cargo test --locked --manifest-path rust/Cargo.toml -p pp-api --test catalog_http
cargo test --locked --manifest-path rust/Cargo.toml -p pp-api --test catalog_http \
  catalog_global_naming_round_trip catalog_global_naming_preserves_source_override
```
