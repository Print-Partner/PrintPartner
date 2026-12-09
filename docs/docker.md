# Docker image

The image is built from `Dockerfile.rust`. It runs `pp-server` with the `desktop_rebuild` feature compiled in and `PP_DESKTOP_REBUILD=1`. A version tag publishes the same signed image under two names, `ghcr.io/print-partner/print-partner` and `ghcr.io/print-partner/pp-server` ([Release image](#release-image)). [Install](INSTALL.md) runs it with Docker Compose. The [limits below](#what-the-rust-only-image-cannot-do-yet) apply.

The Node image (`Dockerfile`) was retired under GRE-1115. Releases up to 3.3.0 published it. Its source is at the pre-cutover commit in [Historical archives](history/README.md#pre-cutover-node-reference). Its data imports into this image: see [Importing Node data](#importing-node-data).

## Scope

- One user. No multi-user accounts, hosted SaaS mode or Postgres.
- The image runs `pp-server`. There is no launchd, systemd or Windows Service mode.
- `PP_DESKTOP_REBUILD=1` is set in this image only. The image crates compile `desktop_rebuild` by default. The runtime switch stays off unless you set it. `pp-desktop` and `pp-drivers` keep the Cargo feature off unless you name it ([Desktop rebuild flag](desktop-rebuild.md)).

## Build

```sh
docker build -f Dockerfile.rust --build-arg PP_COMMIT="$(git rev-parse HEAD)" -t pp-server:test .
```

Without `PP_COMMIT`, the build records the all-zero commit. That is an unversioned local build.

The build has three stages:

1. `web` (Node 24.21.0): `npm ci`, then the desktop web build (`VITE_PRINT_PARTNER_DESKTOP=1 npm run build`). `rust/scripts/build-desktop-manifest.py` then builds the replacement UI (`@print-partner/ui`), stages the shipped community manifests from `manifests/` into `web/dist/manifests`, and writes the measured release manifest, which lists `apps/ui/dist` as `replacement_frontend` and `dist/manifests` as `community_manifests`. The stage fails if `web/apps/ui/dist/index.html` or `web/dist/manifests/registry-index.yaml` is missing.
2. `rust` (Rust 1.99.0): `cargo build --release -p pp-server`. That crate's default features include `desktop_rebuild`. The manifest is embedded through `PP_DESKTOP_RELEASE_MANIFEST`. The process still reads `PP_DESKTOP_REBUILD`, and the runtime stage sets it to `1`.
3. `runtime` (Debian bookworm-slim): the `pp-server` binary, the measured replacement UI (`apps/ui/dist`, which it serves), the measured old frontend (`apps/web/dist`, still shipped), the community manifests (`dist/manifests`), `web/package.json` for the version, `ca-certificates`, `tini`, and the license and notice files in `/usr/share/doc/print-partner/`.

The runtime stage has no Node, npm, npx, Python, GUI or slicer. `scripts/docker-rust-smoke.py` checks this. Every base image is pinned by tag and digest. Release builds pass `PP_APP_VERSION`, `PP_TAG` and `PP_BUILD_DATE` for the OCI labels. `scripts/release.mjs` keeps the `PP_APP_VERSION` default equal to `web/package.json`.

### Release check without Node

A Rust-only start checks the release without Node. When `web/apps/ui/dist` is installed, `pp-core` calls `pp_core::rust_release::snapshot_rust_only_release`, which checks the `replacement_frontend` inventory and keeps the verified bytes for serving. When it is absent, as in an image built before GRE-1387, `pp-core` calls `pp_core::rust_release::verify_rust_only_legacy_release`, which checks the `frontend` inventory instead, and writes `Replacement UI bundle absent` to stderr once the data directory is admitted. A refused start writes only its refusal. Both check:

- The runtime version and commit match the manifest embedded in the binary.
- The selected frontend's file list and digests match exactly. The replacement inventory must include `index.html`, at most 1 MiB.
- The community manifests' file list and digests match exactly.

It does not measure the Node executable, the Node backend, the workspace packages or `node_modules`, so `pp-server` needs no `--node` in this mode. The Node-backed start still runs the full `verify_bundle` and still requires `--node`.

## Run

```sh
docker volume create pp-data
docker run -d --name print-partner \
  -p 127.0.0.1:8080:8080 \
  --restart unless-stopped \
  --read-only --tmpfs /tmp:size=1g,mode=1777 \
  --cap-drop ALL --security-opt no-new-privileges \
  -v pp-data:/data \
  pp-server:test
docker logs print-partner    # bound address and local probe origin
```

- **User.** The image runs as UID 1000, GID 1000 (`ppuser`) from the first instruction. It never starts as root and has no `gosu` or entrypoint `chown`.
- **Writes.** Installation data goes to `/data` only. `pp-server` also writes its storage runtime directory and its status file to `/tmp`. Both are small and fixed in size, so starting the server needs no `/tmp` space that grows with the database. Validating a backup still extracts the backup's database and WAL into `/tmp`, so that step needs room for them. A tmpfs uses memory only for what it holds. With that tmpfs mounted, the root filesystem can be read-only (`--read-only`).
- **Free disk for each start.** Each start's storage preflight copies `print-partner.db` and its WAL into a private `.pp-preflight-<id>` folder in `/data`, checks the copy, and removes the folder. It reads and writes in chunks and never holds a database file in memory, so `/tmp` and memory don't limit the database size. The data volume needs free space for one extra copy of `print-partner.db` and its WAL at each start. With less, the start is refused with a message giving the bytes needed and the bytes available. A start killed during the preflight can leave its folder, and the next start removes it.
- **Capabilities.** `pp-server` needs no Linux capabilities. Drop all of them with `--cap-drop ALL`, and use `--security-opt no-new-privileges`. The image has no setuid helper that needs either.
- **Process tree.** `tini` is PID 1 and forwards signals. `pp-server` is its only child. In Rust-only mode `pp-server` starts no child process.
- **Port.** This image sets `PP_LISTEN_ADDR=0.0.0.0:8080`. Docker publishes it on the host's loopback interface in this example. Open `http://127.0.0.1:8080` after obtaining a bootstrap URL (see [Sign in](#sign-in)). For a different published port, LAN address or specific-IP bind, replace the URL's host and port with that reachable address, keeping its path and query private.
- **Admission.** `PP_LISTEN_ADDR` takes an IP address and port; malformed values fail startup. It requires the Rust-only runtime. Without it, the server keeps the saved loopback port. Desktop startup never reads this setting. Requests in explicit listener mode require a literal-IP Host; DNS names, forwarded headers and cross-site requests are refused. Browser mutations require an Origin matching that Host, including the published port.
- **LAN exposure.** Publishing with `-p 8080:8080` exposes the listener on host network interfaces. Bootstrap admission and account login still apply, and MCP needs an API key ([Connect an MCP client](#connect-an-mcp-client)). Plain HTTP does not encrypt credentials, sessions or API keys. Use the loopback-only mapping above for local use. This setting does not enable desktop network sharing.
- **Upgrading from host networking.** This image keeps `PP_LISTEN_ADDR=0.0.0.0:8080` so port publishing works without an extra environment variable. The old `--network host` command now listens on every host interface over plain HTTP. Replace that command with the `-p 127.0.0.1:8080:8080` command above for local-only host access. To keep host networking on loopback only, add `-e PP_LISTEN_ADDR=127.0.0.1:8080`:

  ```sh
  docker run -d --name print-partner --network host \
    -e PP_LISTEN_ADDR=127.0.0.1:8080 \
    --restart unless-stopped \
    --read-only --tmpfs /tmp:size=1g,mode=1777 \
    --cap-drop ALL --security-opt no-new-privileges \
    -v pp-data:/data \
    pp-server:test
  ```

- **Container networks.** Other containers on the same Docker bridge or Compose network can reach port 8080 without any `-p` mapping. A loopback host mapping does not isolate those containers. `-P` publishes exposed ports on all host interfaces; use the explicit loopback mapping above instead.
- **Rate limits.** When docker-proxy forwards connections, every client appears as the proxy's IP address and shares one rate-limit bucket. Forwarded headers do not restore client identities; this listener refuses them.
- **Logs.** Stdout carries the origin and, at shutdown, the receipt. Stderr carries `pp-server`'s events at INFO and above, one JSON row each (`time` in epoch seconds, `level` as a pino number, `target`, `message` and fields), with secrets scrubbed as in `core.log`. Each start logs `pp_server_ready` with the origin. Both reach `docker logs`. This destination and format are provisional ([GRE-1457](https://linear.app/greetz/issue/GRE-1457)). The desktop app writes the same rows to `core.log` instead.

## Sign in

A browser gets in through a single-use sign-in URL. Ask the running server for one:

```sh
docker exec print-partner pp-server bootstrap-url --data /data
```

The command prints `http://127.0.0.1:<port>/__desktop/bootstrap?token=<64 hex digits>`. With `PP_LISTEN_ADDR` bound to a specific IP, it prints that IP and the bound port instead, the origin `pp-server` announces at startup. For a different published port or a LAN address, replace its host and port with the reachable IP address; keep the path and query private. Open it within 60 seconds. It works once, then sets the session cookie. Run the command again for a new URL; at most four unused URLs stay valid at a time, and a fifth replaces the oldest. The replacement UI then opens its setup screen to create the owner account on first run, and its sign-in screen later whenever the browser has no valid session ([GRE-1429](https://linear.app/greetz/issue/GRE-1429)).

- **Where the URL goes.** Only to the terminal that ran the command. `pp-server` does not print or log it, and it is not in `docker logs` or the status file.
- **Who can get one.** Only the account that owns `/data`, UID 1000 in this image. `docker exec` runs as that user by default. `pp-server` hands the URL over a Unix socket, `/data/.pp-server-bootstrap.sock`, with mode 0600, and it also checks the connecting process's UID. Another UID, root included (`docker exec -u 0`), is refused. The command also refuses a directory the caller does not own or that other accounts can write, and a socket whose server runs as another account. With a host bind mount for `/data` and no user-namespace remapping, a host process running as the data directory's UID can also reach the socket and get a URL. That is by design: that account already owns the data.
- **No server running.** The command exits 1, prints `bootstrap-url: No pp-server is running on /data` to stderr, and changes nothing. If minting fails for another reason, the command says `pp-server could not create a sign-in URL; its stderr says why`, and `pp-server` writes the reason, never a URL, to its stderr.
- **The socket.** Only a Rust-only start (`PP_DESKTOP_REBUILD=1`, as in this image) creates it, after startup, and removes it on shutdown. A socket left by a crashed server is replaced at the next start. If something else exists at that name, `pp-server` leaves it, prints `pp-server bootstrap-url is unavailable` to stderr, and serves without headless sign-in. The same happens when the socket path is too long for a Unix socket name: 107 bytes on Linux, 103 on macOS. `/data` is far below either.

## Connect the desktop app

The desktop app can show this install as a [Connected app](desktop.md#connected-app). It holds no data: everything stays in `/data` here.

1. Publish the port on an address the desktop computer can reach, for example `-p 192.168.1.20:8080:8080`. The listener serves plain HTTP and accepts literal IP addresses only, so keep it on the home network.
2. Get a sign-in link as in [Sign in](#sign-in) and replace its host and port with that address.
3. In the desktop app, choose **Connect to another install…** and paste the link within 60 seconds.

The app remembers `http://192.168.1.20:8080`, never the link. A window that has quit, or a restarted container, needs a new link: paste it through **Change address…**. This install has no Share on network switch; it is always on the network and always asks for sign-in.

## Connect an MCP client

MCP answers at `/mcp` and `/api/v1/mcp` on the published port, for example `http://127.0.0.1:8080/api/v1/mcp`. Every MCP request needs an API key; the sign-in cookie is not one. A valid key is admitted from any address the listener admits, a LAN peer included, through the same key guard as a desktop loopback start. No address is trusted without a key.

Make a key while signed in. The replacement UI has no key screen yet, so use `curl` and `jq` with a sign-in URL and your account:

```sh
url=$(docker exec print-partner pp-server bootstrap-url --data /data)
curl -s -c pp.jar -o /dev/null "$url"
read -r -p 'Email: ' email; read -r -s -p 'Password: ' password; echo
email="$email" password="$password" jq -n '{email: $ENV.email, password: $ENV.password}' |
  curl -s -b pp.jar -c pp.jar -H 'Origin: http://127.0.0.1:8080' -H 'Content-Type: application/json' \
    --data @- http://127.0.0.1:8080/auth/login
unset password
curl -s -b pp.jar -H 'Origin: http://127.0.0.1:8080' -H 'Content-Type: application/json' \
  -d '{}' http://127.0.0.1:8080/settings/api-keys
rm pp.jar
```

The password stays out of shell history and every process's argument list. The last command prints the key once, as `"key":"ppk_..."`; keep it secret and clear the terminal if others can see it. `GET /settings/api-keys` lists keys and `DELETE /settings/api-keys/{id}` revokes one, with the same sign-in cookies.

Configure the MCP client with the URL and the header `Authorization: Bearer ppk_...` (or `X-Print-Partner-API-Key: ppk_...`). The client sends no Origin and no cookie. Answers:

- A valid key opens an MCP session; `tools/list` and the read tools work.
- No key, or a key that is unknown, revoked or expired: `401` with `{"detail":"Valid API key required"}`, and no session. A POST or DELETE with neither a key nor an Origin is refused earlier with `403`, and so is any request whose Origin does not match the listener, even with a valid key.
- Host, Origin, forwarded headers and DNS names follow the [Admission](#run) rules above. MCP also has its own budget of 1000 requests a minute for valid keys, and a separate bucket per peer for requests without one ([Assistant MCP](assistant-mcp.md)).

Over a LAN, plain HTTP sends the key unencrypted. Prefer the loopback-only mapping, or reach the host through an encrypted tunnel.

A client that launches only stdio MCP servers can run the bridge inside the container: `docker exec -i -e PRINT_PARTNER_API_KEY print-partner pp-server mcp-stdio --url http://127.0.0.1:8080/api/v1/mcp`. It forwards to this server with the key and never opens `/data`; see [Stdio bridge to the running core](assistant-mcp.md#stdio-bridge-to-the-running-core).

## Volumes and the data directory

`/data` holds the SQLite database (`print-partner.db` with its WAL), the ownership marker `.pp-rust-owned.json`, the lock `printpartner.lock`, the sign-in socket `.pp-server-bootstrap.sock` while the server runs, and the `sources`, `repos`, `covers`, `thumbs` and `exports` folders. `desktop.toml` appears only on a volume created by an image without `PP_LISTEN_ADDR`. This image ignores its saved port, and a fresh volume started from this image has no `desktop.toml`. Use a named volume or a local directory. Do not use a network filesystem.

The storage writer opens only an empty directory or one that already carries the ownership marker. It refuses a non-empty directory without the marker and leaves it unchanged. So a Node image volume cannot be mounted directly; see [Importing Node data](#importing-node-data).

### Volume ownership

A new named volume takes the image's `/data` ownership (1000:1000, mode 0700). A bind mount keeps the host directory's ownership, so make it writable by UID 1000 first:

```sh
mkdir -p ./pp-data && sudo chown 1000:1000 ./pp-data && chmod 0700 ./pp-data
```

To run under another UID, pass `--user UID:GID` and give `/data` that owner.

To change an existing volume's owner, for example a volume a different UID wrote, run a one-off root container with the same image and no network. Nothing else should be using the volume:

```sh
docker stop print-partner
docker run --rm --network none --user 0:0 --entrypoint chown \
  -v pp-data:/data pp-server:test -R 1000:1000 /data
```

This is the only step that runs as root, and it is an explicit, one-time command.

## Health

`pp-server --status-file PATH` keeps a small JSON file. It holds the process ID, a state (`starting`, `ready` or `stopping`) and, once ready, a local probe origin. The file is written atomically and removed on exit. The image passes `--status-file /tmp/pp-server.status.json`.

`pp-server healthcheck <liveness|readiness> --status-file PATH [--timeout-ms N]` reads that file:

| Probe | Passes when |
| --- | --- |
| `liveness` | The recorded process is alive. Once the state is `ready`, the gateway must also answer. Passes while `starting` and `stopping`. |
| `readiness` | The state is `ready` and the gateway answers. Fails while `starting`, which covers the storage lease, the ownership marker decision and schema migrations. Also fails while `stopping`. |

"The gateway answers" means one `GET /health` with no cookie to the recorded local origin, which must return an HTTP status below 500 within the timeout (default 2000 ms, at most 10000 ms). The gateway refuses a request without a session with 401 before admitting it, so the probe creates no session, job or printer contact. The probe reads no secret. A missing, malformed or oversized (over 4 KiB) status file fails both probes. The command exits 0 on pass and 1 on fail.

The image's `HEALTHCHECK` runs `readiness` every 30 s, with a 5 s timeout, a 120 s start period for migrations, and 3 retries.

## Stop

`docker stop` sends SIGTERM. `pp-server` sets the status file to `stopping`, drains the gateway, shuts the storage writer down, prints its shutdown receipt as the last log line, and exits 0. Mutations get up to 5 seconds to drain. The smoke test stops with the default 10-second timeout.

`pp-server` registers its signal handlers after startup finishes. A SIGTERM during startup (lease, preflight, migrations) ends the process at once with exit 143 and no drain; SQLite transactions keep the database consistent, and the next start recovers.

Signing out (`POST /auth/logout`) revokes the account session and clears its cookie; `pp-server` keeps serving. The browser keeps its admission from the sign-in link, so signing in again (`POST /auth/login`) needs no restart and no new `pp-server bootstrap-url`. The old session authorizes no new request; an event or printer stream it opened ends at its next session check, within about 15 seconds. On the desktop app, signing out still ends the runtime.

## What the Rust-only image cannot do yet

- **No DNS names or reverse proxy.** The explicit listener accepts literal IP addresses only. Desktop [Network sharing](network-sharing.md) remains unimplemented and off by default.
- **MCP has keys only.** MCP needs an API key ([Connect an MCP client](#connect-an-mcp-client)). There is no OAuth, no per-tool permission, no TLS and no key screen in the replacement UI yet.
- **No GitHub or Discord sign-in.** These providers are unavailable on the explicit listener: their callback URL is built from the loopback origin, and the listener refuses the provider's cross-site redirect back to `/auth/callback`. This image configures neither provider ([GRE-974](https://linear.app/greetz/issue/GRE-974)); sign in with the owner account's email and password.

## Smoke test

```sh
python3 scripts/docker-rust-smoke.py pp-server:test
```

The script needs Linux and Docker. It checks that the runtime has no Node, npm, npx or Python. It checks that the image user is 1000:1000, that `PP_DESKTOP_REBUILD=1` is set, and that `pp-server healthcheck --help` works. It then starts the image hardened as in [Run](#run), on a new named volume. Both probes must pass, and Docker must report the container healthy. The script signs in with `docker exec <container> pp-server bootstrap-url --data /data`. The URL must work once and be refused the second time, its token must not appear in `docker logs`, and the same command as root (`docker exec -u 0`) must fail. With that sign-in, `GET /` must return the image's `apps/ui/dist/index.html` with one style nonce element added, and `docker logs` must not contain `Replacement UI bundle absent`. Its CSP `connect-src` must name `ws://127.0.0.1:<published port>/ws/printers`, the authority the browser used. The script then registers an account through the API. It then stops the container with SIGTERM, which must exit 0 with a complete receipt while only `tini` and `pp-server` ran. It starts a second container on the same volume and logs in with the stored account. The script reaches /health and sign-in through the published host loopback port over the Docker bridge. It verifies non-loopback login requirements: after each such request the container's `/proc/net/tcp` or `/proc/net/tcp6` must show a non-loopback peer on port 8080, in an open or closing state such as `TIME_WAIT`, within 2 seconds. `scripts/test_docker_rust_smoke.py` unit-tests that check. Over the published port, from a non-loopback peer, it makes an API key with the signed-in session, connects to `/mcp` and `/api/v1/mcp` with it, lists tools and runs `list_plans`, and checks that no key or a wrong key gets `401` (`403` without an Origin either) and no session. It records the bound address 0.0.0.0:8080. It never prints a sign-in URL or cookie. It still reads the test-only credential file to check that no Node child started. It removes its containers and volume on exit.

## CI and release builds

In `.github/workflows/rust-image.yml`, every push to `main` and every merge group builds the image twice, each on its own native runner, and runs the smoke test on each: `rust image` on amd64 (`ubuntu-latest`) and `rust image (arm64)` on arm64 (`ubuntu-24.04-arm`). Ready pull requests run the same two jobs when `scripts/ci-path-filter.py rust-image` selects the diff (fail-closed: skipped only when every changed path is under `docs/`, root Markdown other than the copied legal notices, non-build governance/sync/evidence scripts, or `.github/` files other than `rust-image.yml`). The arm64 job also checks that the loaded image is `linux/arm64`. Neither is a required check.

### Release image

A version tag (`v*.*.*`) runs `.github/workflows/release.yml`. After the web quality checks and the manifest validation pass, the `release` job checks the tag identity. The `rust-image` jobs then build `Dockerfile.rust` on the same two native runners, without the GitHub Actions cache. Each job:

1. Builds and loads the image for its architecture, then runs `scripts/docker-rust-smoke.py` on it.
2. Pushes the same build by digest, with no tag, with an SPDX SBOM (`sbom: true`) and SLSA provenance (`provenance: mode=max`) attestation.
3. Checks that the pushed image's layer digests equal the smoke-tested image's, and only then tags that digest `ghcr.io/print-partner/pp-server:commit-<commit>-<arch>`.

A rerun skips an architecture whose tag exists, because only a verified image gets that tag.

`rust-image-publish` then joins the two into `:commit-<commit>` with the release's OCI annotations. It checks that the index holds exactly one amd64 and one arm64 image, each with an attestation manifest, and that each has an SPDX SBOM and provenance that records the release commit. It then signs the index by digest with the release key and adds the immutable `:<version>` alias. It never moves `latest`. A rerun reuses a candidate that already exists. `scripts/registry-tag-state.sh` decides whether a tag exists: only buildx's not-found error for that reference counts as absent, and any other registry error fails the job, so an unreadable `:<version>` is never overwritten.

The `publish` job copies that signed index unchanged to `ghcr.io/print-partner/print-partner:commit-<commit>` and checks that the copy has the same digest. It signs it under that name, writes and signs `release-identity.json` with that digest, creates or verifies the GitHub Release, adds `:<version>`, and moves `:latest` when GitHub marks this tag as the latest release. Both names therefore hold one smoke-tested image.

Verify a release by digest:

```sh
DIGEST="$(docker buildx imagetools inspect ghcr.io/print-partner/print-partner:<version> | awk '/^Digest:/ { print $2; exit }')"
cosign verify --key cosign.pub "ghcr.io/print-partner/print-partner@$DIGEST"
cosign verify --key cosign.pub "ghcr.io/print-partner/pp-server@$DIGEST"
docker buildx imagetools inspect "ghcr.io/print-partner/pp-server@$DIGEST" --format '{{ json (index .SBOM "linux/arm64") }}'
docker buildx imagetools inspect "ghcr.io/print-partner/pp-server@$DIGEST" --format '{{ json (index .Provenance "linux/arm64") }}'
```

Use cosign v3.0.6 or later to verify release images and `release-identity.json.sigstore.json` blobs. The release workflow signs with cosign v3.0.6. Cosign v3 stores each image signature as a Sigstore `v0.3` bundle (`application/vnd.dev.sigstore.bundle.v0.3+json`) attached as an OCI referrer, and cosign v2 cannot read those bundles.

To go back to cosign v2 signing for a release, set `cosign-release: v2.6.1` in `.github/workflows/release.yml` and `.github/workflows/release-signing-check.yml`.

`scripts/test_rust_image_workflows.py` pins these jobs, runs the publish job's index check on sample indexes, and runs `registry-tag-state.sh` against a fake `docker`.

## Importing Node data

Node and Rust never share a live data directory. Stop Node, keep that data folder, and import into a new folder. The cutover in [Architecture](architecture.md#whole-runtime-cutover-and-rollback) and the [Whole-runtime cutover runbook](cutover-runbook.md) is the same: the pre-cutover copy stays where it is.

```sh
PP_DESKTOP_REBUILD=1 pp-server import --from <Node data folder or full backup> --dry-run
PP_DESKTOP_REBUILD=1 pp-server import --from <Node data folder or full backup> --data <new folder>
```

The Rust-only image sets `PP_DESKTOP_REBUILD=1`. `--from` is a stopped Node data folder or a full backup, format 2 or the format 1 that v3.3.0 and earlier wrote. `--data` must be absent or empty. The dry run writes nothing to the source. The import copies into the new folder and writes `.pp-rust-owned.json` last. Start `pp-server` with `--data` pointed at that folder. The report says `complete: true` when every inventory row is converted or checked and every Source path leads into the copy. Refusals, the report and what each row becomes are in [Node import](node-import.md).

The import's last line says what `--data` now holds, for example `destination: an imported installation, ready to start with --data`. After a refusal or failure it says `destination: absent or empty; ...`, so import again into it, or `destination: an import that did not finish or is still running; ...` or `destination: this import's partial copy, ...`, so import into a new, empty folder. The Rust-only image's `pp-server` refuses to start on a folder that holds the import's `.pp-import/` or `import-report.json`, even through a link: it exits 1 and leaves the folder unchanged. An import that fails while moving its copy into place leaves neither, and a later import into it ends with `destination: a database without an ownership marker: ...`; see [Node import](node-import.md) for that case. The Node folder is never changed. The import and first-run setup write no network setting and turn no sharing on; the server listens where `PP_LISTEN_ADDR` says, as before.

## To be written

- Backup and restore for the image.
