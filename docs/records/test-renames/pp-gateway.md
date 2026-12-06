# pp-gateway test renames

[Rename rules and crate index](../test-renames.md). Add rows only for this crate.

GRE-1414 moved these suites from their own test binaries into the library's unit
tests, because `Gateway::respond` now compiles only for unit tests and the
`test-support` feature. Test function names are unchanged, so
`-E 'test(ticket_t_15_guards) | test(ticket_t_40)'` still selects them; `--test` and
`binary(...)` filters for the old binaries match nothing.

| Old file | New file | Ticket |
| --- | --- | --- |
| `rust/crates/pp-gateway/tests/ticket_t_15_guards.rs` | `rust/crates/pp-gateway/src/tests/ticket_t_15_guards.rs` | GRE-454 |
| `rust/crates/pp-gateway/tests/ticket_t_40.rs` | `rust/crates/pp-gateway/src/tests/ticket_t_40.rs` | GRE-376 |
