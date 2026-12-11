# GRE-818: compose rebuild HTTP clients without mounting

> **Retired gates:** RET-04 removed the `desktop_rebuild` Cargo feature and the `PP_DESKTOP_REBUILD` switch (GRE-2204, GRE-2209, GRE-2219). This page records the slice as it shipped. Every `desktop_rebuild` or `PP_DESKTOP_REBUILD` condition below now always holds, and the flag-off behavior it describes no longer exists.

With the default-off `desktop_rebuild` feature compiled,
`pp_core::rebuild_api::clients` returns a `RebuildHttpClients` bundle
(auth, drafts, builds) only when the stored `PP_DESKTOP_REBUILD`
value is exactly `1` or `true`. Otherwise it returns `None` before opening
any client. Catalog is omitted: `admit_catalog_routes` takes the shared
`WriterOwner` and creates a credentialed catalog client per request
(GRE-819). `RebuildHttpClients::close` drops the owned handles; `WriterOwner`
still owns storage shutdown. No HTTP routes are registered in this slice.

```sh
cargo check -p pp-core --locked --manifest-path rust/Cargo.toml --no-default-features
cargo test -p pp-core --locked --manifest-path rust/Cargo.toml \
  --lib application_host_flag_off_constructs_no_rebuild_clients \
  -- --exact --test-threads=2
cargo test -p pp-core --locked --manifest-path rust/Cargo.toml \
  --lib application_host_closes_owned_clients \
  -- --exact --test-threads=2
```
