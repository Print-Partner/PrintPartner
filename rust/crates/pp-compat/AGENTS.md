# Node compatibility bridge

Frozen, retiring into `pp-core` (`GRE-1115` `RET-02`). Node supervision and the private IPC channel have been retired; only log writing/reading, redaction, and the legacy `Status` enum remain until moved into `pp-core`.

When evaluating removal of the bridge, read [Whole-runtime cutover](../../../docs/adr/0010-whole-runtime-cutover.md).

Run from the repository root:

```sh
cargo nextest run --manifest-path rust/Cargo.toml -p pp-compat
```

- Do not grow the compatibility bridge or add new domain operations.
- Do not retire Node before replacement acceptance and cutover approval.
