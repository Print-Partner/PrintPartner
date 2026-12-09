# Release

This page will describe how Print Partner builds, signs and publishes each release. It is a stub until the release milestone lands.

## Today

A tag that matches `v*.*.*` starts `.github/workflows/release.yml`. The workflow runs the web quality checks and the manifest validation. Then it builds `Dockerfile.rust` on native amd64 and arm64 runners, smoke-tests each image, publishes the signed image as `ghcr.io/print-partner/pp-server` and `ghcr.io/print-partner/print-partner` with one digest, and creates the GitHub Release ([Release image](docker.md#release-image)). The Node image is no longer built (GRE-1115). [Release history](../CHANGELOG.md) lists past releases. [Operations](../OPERATIONS.md) describes upgrades.

### Image location after the organization move

Releases up to 3.3.0 are at `ghcr.io/poitee/print-partner`. Container packages belong to an account and did not move with the repository on 2026-11-07, so the release workflow publishes the next release to `ghcr.io/print-partner/print-partner`, with `org.opencontainers.image.source` set to `https://github.com/Print-Partner/PrintPartner` so GHCR links the new package to this repository. The workflow's `GITHUB_TOKEN` keeps `packages: write`; no new secret is needed. Old tags stay pullable at the old path.

Until that release, `docker-compose.yml` names the new path for the Rust image, which no published tag holds yet, so `docker compose up --build` builds it. `README.md`, `web/DEPLOY.md` and `OPERATIONS.md` still name the old path, because 3.3.0 exists only there. `node scripts/release.mjs prepare` rewrites them to the new path along with the version. `scripts/verify-print-partner/compose.verify.yml` is not a release sink and stays pinned to 3.3.0 at the old path.

The first push creates the organization package, so Chad checks two settings before the next tag:

1. Organization **Settings > Packages**: members may create public container packages, so the release job's `GITHUB_TOKEN` can create `print-partner`.
2. After the release job pushes, the `print-partner` package page: visibility is public, so the Compose files pull without logging in, and **Manage Actions access** lists `PrintPartner` with write access.

## Check health parity fixtures

`pp-api`'s `auth_health_parity` suite replays the recorded
`fixtures/parity/auth-health/node.json` snapshot in Rust without running live
Node or `npm --prefix web ci` (the live `--check` and
`node_health_snapshot_is_current` checks were retired). Run the Rust comparison
before tagging a release:

```sh
CARGO_BUILD_JOBS=3 cargo test --manifest-path rust/Cargo.toml --locked -p pp-api --test auth_health_parity
```

See [Run pp-api health parity tests](../rust/README.md#run-pp-api-health-parity-tests)
for test prerequisites and the [fixture contract](../fixtures/parity/auth-health/README.md)
for intentional differences. Fixes to production health behavior require a
separate change.

## Target

- macOS first, as signed and notarized DMGs.
- Windows installers and Linux packages before 1.0.
- Signed updates that refuse an unsafe schema change.
- The single-user Rust Docker image.

## To be written

- How to cut a release and who approves it.
- How signing keys are held and rotated.
- How the updater checks schema compatibility and recovers.
- The startup, memory and idle-CPU measurements for each release.
