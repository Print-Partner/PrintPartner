# pp-testkit

Disposable Print Partner data directories for tests, and the format of the Rust ownership marker file. Crates use it only as a dev-dependency.

Current ownership and allowed dependencies: [Architecture](../../../docs/architecture.md#crates-and-allowed-edges) and [ADR 0009](../../../docs/adr/0009-keep-crates-and-deepen-modules.md). [ADR 0007](../../../docs/adr/0007-rust-crate-layout.md) is historical dependency evidence only.

## Purpose

- Creates a fresh temporary data directory per test (`Installation`) and deletes it on drop, so tests never touch a real data directory.
- Defines the ownership marker `.pp-rust-owned.json` (`Marker`) and the corrupt forms tests must refuse (`Corruption`).
- Builds Node schema 31–34 databases from the pinned `pp-storage/data/historical/schema-{31,33,34}.ts`.
- Fills that database and its directory with a small synthetic Node installation (`node_installation`), for tests of the Node import.

## Not responsible for

- The real lease, migrations, and SQL: `pp-storage`. No product code reads the marker yet; only this crate defines it.
- Release builds. `rust/scripts/check-boundaries.py` refuses `pp-testkit` as a normal or build dependency.

## Interface

| Item | What it does |
| --- | --- |
| `Installation::create(spec)`, `create_in(parent, spec)` | New directory under the system temp directory or under `parent`. `path`, `marker_path`, `database_path`, `entries`, `write_marker`, `write_corrupt_marker`, `remove_marker`. |
| `Fixture` | Named cases: `Empty`, `EmptyWithLeaseLeftovers`, `NodeSchema34`, `RustMarked`, `MarkedCorrupt`. Converts into a `Spec`. |
| `Spec`, `LeaseForm`, `MarkerState` | Custom contents: lease leftovers (`RustFile` or `NodeDirectory`), a Node database, and a marker state. |
| `Marker` | `new`, `to_bytes`, `parse` (refuses unknown keys, versions, owners, and timestamp shapes; errors are `MarkerError`). |
| `snapshot(root)`, `Snapshot` | Recursive listing of a directory with every file's bytes, for byte-for-byte unchanged checks. |
| `state_graph` | `StateGraph`, `StateGraphError`: captures every SQLite table's sorted rows and SHA-256 digests of non-sidecar files under a data directory. |
| `allowed_in_empty`, `allowed_in_node_lease` | Entry names that still count as an empty data directory. |
| `MARKER_FILE`, `MARKER_VERSION`, `MARKER_OWNER`, `FIXTURE_CREATED_AT`, `DATABASE_FILE` | Format constants. |
| `ClosedPort` | A loopback address that refuses connections and that no other process can take while the value lives. `listen` starts accepting on it. Use it instead of a port that was bound and released. |
| `moonraker` | Loopback Moonraker simulators on their own thread: `RecordedPrinter` replays replies in request order; `RoutedPrinter` answers by request target (unlisted targets get 404, `{ORIGIN}` becomes its origin). Both record request lines and never initiate a connection. `RoutedPrinter::request_heads` also exposes request headers (never upload bodies) for no-start assertions. |
| `moonraker::fault` | `FaultPrinter` consumes a complete request (up to 1 MiB), then waits for an explicit effect/reply decision. `Reply::Accepted` answers 201, `Lost` closes without a reply, and `Hold` accepts the fake effect while withholding its reply. Counts distinguish received requests from accepted effects; `accept` waits for acknowledgement. |
| `node_installation` | `populate(directory)` fills a `Fixture::NodeSchema34` directory with synthetic Sources, Builds, settings in Node's stored shapes, a Source snapshot under `repos/` and `custom_filaments.json`. `BUILDS`, `SOURCES`, `PRINTERS`, `UNMATCHED_PRINTS` and `INTEGRATION_SECRET` say what it wrote. |
| `node_schema` | `write_schema_{31,32,33,34}_database`, `schema_{31,32,33,34}_statements`, `parse_schema_migrations`, `execute`, `stamp_schema_version`, `SCHEMA_{31,33,34}_COMMIT`, `SCHEMA_{31,33,34}_SHA256`, `SCHEMA_{31,33,34}_SOURCE`. |

No binaries.

## Effects and flags

- Writes only inside the directory it creates: marker files (mode 0600 on Unix), lease leftovers such as `printpartner.lock` and `.desktop-lease`, and `print-partner.db` (WAL, foreign keys on).
- No env vars or child processes. The `moonraker` simulators listen on a loopback port in their own thread.
- No Cargo features.

## Tests

Unit tests are in `src/tests.rs`; `src/lib.rs` has one doc test. `pp-storage` uses the crate in `rust/crates/pp-storage/tests/testkit_installations.rs`.

The core send-worker recovery tests use the fault printer to inspect persisted
intent before releasing the fake effect. It never initiates outbound traffic.
Test-side waits (`request` and `accept`) and each in-progress HTTP request read
or reply write are bounded by five seconds; the reply gate waits for an explicit
`accept` call or stop signal rather than timing out on its own. An early close
or incomplete request is ignored without stopping the accept loop. Dropping
`FaultPrinter` sets its stop flag, sends a stop signal to the reply gate, and
joins its thread without relying on a loopback self-connect. It supports
Content-Length requests only, as emitted by the checked printer upload/start
transport.

```sh
cargo nextest run --manifest-path rust/Cargo.toml -p pp-testkit
cargo test --manifest-path rust/Cargo.toml -p pp-testkit --doc
```
