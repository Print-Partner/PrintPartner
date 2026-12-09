# Print Partner web platform

TypeScript monorepo for the browser-hosted Print Partner.

## Layout

| Package | Path | Role |
|---------|------|------|
| `@print-partner/ui` | `apps/ui` | React UI, Rust core only. See [its README](apps/ui/README.md) |
| `@print-partner/rust-client` | `packages/rust-client` | Client generated from the Rust routes. See [its README](packages/rust-client/README.md) |

## Quick start

```bash
cd web
npm ci
PP_UI_CORE_URL=http://127.0.0.1:8080 npm run dev -w @print-partner/ui
```

The UI runs against a Rust core at `PP_UI_CORE_URL`; see [its README](apps/ui/README.md). The Node API (`apps/server`) was deleted in GRE-1115.

## Deploy

The Rust core serves this UI in the desktop app and the Docker image. See [Docker image](../docs/docker.md).

## Test changes

```bash
cd web
npm test
```

Run `npm run quality` before opening a pull request. It runs linting, type checks, unit tests, workflow smoke tests, the production build, and browser tests.

## Changelog

See the repository [CHANGELOG.md](../CHANGELOG.md).
