# Print Partner Next

Use this workshop to plan a kit and track each physical copy through printing, inspection, reprints and assembly. It is a separate Rust application for one maker. Every client uses the same Rust host and embedded browser interface. You can run it on its own or open a window connected to an existing host.

This is an unsigned development build. Give it a new, private data directory. It has its own file format. Keep previous installations and their data separate. No conversion, live switchover, account service or printer setup runs on first use.

## Open a workshop

Build from this directory with a recent Rust toolchain, Cargo, a C compiler and CMake. Development used Rust 1.100.1 on x86-64 Linux. The application has no Node runtime or frontend build step.

```sh
cargo build --release --locked --bins
target/release/printpartner-next --desktop --data "$HOME/.printpartner-next"
```

Desktop opens a dedicated Chromium profile and stops the host when the app window closes. Give `--browser /absolute/path/to/chromium` or set `PP_NEXT_BROWSER` if auto-detection misses the browser. On Linux, desktop integration secrets use Secret Service via `/usr/bin/secret-tool`. Use the same launch mode for a given workshop.

For a browser on the same computer, omit `--desktop`. The default is a loopback address on an available port. On first use, open the private `Open.html` in the data directory to set the owner password. Treat it as a private setup link. Use `--listen 127.0.0.1:8181` for a stable local address. Keep this process running while using the app.

To connect the desktop window to a running workshop, use

```sh
target/release/printpartner-next --desktop --connect http://127.0.0.1:8181
```

Connected mode keeps a separate browser profile per origin. Only the host opens a database. A non-loopback origin requires HTTPS. A second writer cannot open the same workshop.

## Try it without a printer

1. Select **Try the example**. The Kestrel build has 24 required pieces, eight already verified, including two fitted.
2. Select **Check pieces**, mark Gantry corner 2 for reprint, choose **Rest good** and save. The total becomes 11. Reload, find that same corner and select **Undo** to return to eight.
3. In **Plan** change a quantity. The draft saves separately. Review changed files, carried credit, missing requirements and any copies that would retire. The accepted build stays available. A fitted copy must come out of Assembly before it can retire.
4. In **Batches**, split the remaining pieces into groups. In **Production**, arrange a plate, pin a part or export a pack. Printing elsewhere works too. Checking a piece off does not require a batch or printer.
5. To plan a real kit in an empty workshop, use **New build** and **Add files**, or start from **Library**. Choose files in each layer. Resolve overlapping slots, set quantities, colors, materials and pending decisions. Use **Save preset** to reuse chosen settings on another build.
6. Turn on **Orders** in **Settings → Preferences** to see name, customer, order number and due date together. Customer requests stay separate. Choose a home screen and decide which optional tools appear. Visibility and communication are separate settings.

Use Ctrl or Command + K for search, G then B for Builds, G then T for Today, G then N for all build notes, G then comma for Settings, and N for a new build. Under **History → All build notes**, search for a build or phrase. Select a build name to focus that exact note. In Bench, F fills a part, a digit picks a quantity, P opens the plate picker and Shift-click selects a range. **Help and shortcuts** is available from the header.

## Recovery and access

- **Settings → Full backup** includes the journal, plans, source files and toolpaths. It contains private information. Store it privately. Inspect it before relying on it. Test a restore in a fresh location. The original can stay open.
- **Inspect backup** offers restoration only in an empty workshop. Alternatively stop the destination host and use the command below. Start that directory afterwards and set up its own login. Neither method restores active connections, passwords, device keys, pending assistant proposals or automatic delivery requests.
- **Sync copies** compares descendants of the same backup. Use a light transfer when both sides have all the files. Use a full backup after adding files. Review conflicts, apply, then export back to the other side. Keep both originals until the exchange agrees. A rejected change remains in history. No sends or deductions replay.
- **Paired devices** creates a one-time code valid for five minutes. Pairing defaults to view only. Device and assistant keys expire after 14 days. Revoke individual devices or change the owner password to sign out all devices and invalidate outstanding keys and codes.
- A disconnected browser can read loaded records and keep an unfinished inspection in the current tab. Reconnect and explicitly save. For editing independently without the server, start a separate local copy from a backup.

```sh
target/release/printpartner-next --data "$HOME/.printpartner-restored" --restore /path/to/full.ppnext
```

## Docker on the same computer

Build on Linux with `bash tools/image.sh printpartner-next:local` after the release build. The script copies the executable, runtime libraries and CA bundle into an empty build context. It does not copy your workspace or download a base image. The packaged image is already built and has its own tag.

Use a new private directory, an unused local port and an owner-readable password file containing at least 12 characters. Mount that file for initialization. Remove the file mount and its environment variable on later launches. For an existing installation the stored password remains authoritative.

```sh
install -d -m 700 "$HOME/.printpartner-next-server"
docker run --rm --read-only --cap-drop ALL --user "$(id -u):$(id -g)" \
  -p 127.0.0.1:8181:8080 \
  -v "$HOME/.printpartner-next-server:/data" \
  -v "$HOME/.printpartner-initial-password:/bootstrap:ro" \
  -e PP_NEXT_PASSWORD_FILE=/bootstrap -e PP_NEXT_ORIGIN=http://127.0.0.1:8181 \
  printpartner-next:local
```

Open [the local workshop](http://127.0.0.1:8181). The host requires its configured Host and origin. Keep any remote deployment behind an owner-managed HTTPS proxy that preserves Host and streams events. For example, keep a loopback listener on the host, supply `--share --public-origin https://workshop.example` and configure the proxy separately. No remote access or proxy is set up by this project.

## Optional tools

- Use **Farm** for manual printer profiles first. Enable communication separately under **Settings**. Review the destination, mode and file before every send. Upload only is the default. **Upload and start print** can move a real machine. A timeout means the outcome is unknown. Check the printer and its history, then reconcile. Never resend to test a connection.
- **Inventory and notifications** supports Spoolman consumption review and optional destinations. **Delivery log** records unknown outcomes. Home Assistant and Bambu LAN connections read status. The latter requires the printer CA, serial and access code.
- **Issue assistant key** creates a bearer key for `/mcp`. An authenticated assistant can stage proposals. Inspect them under **Review proposals** and authorize only the intended change. A draft still needs plan acceptance. Give the key only to a client you trust to confirm changes. A browser session alone cannot call MCP.
- **Local slicer** uses `--slicer /absolute/path/to/executable` to open a reviewed 3MF in OrcaSlicer, Bambu Studio or PrusaSlicer. For automated slicing run the separate optional utility below and configure its loopback address and token under **Slicing**. Use a private token file of at least 32 characters. The operator chooses the executable and optional `--profile` INI. Check the resulting G-code against your machine and material. The service has no printer connection.
- For STEP mesh previews on Linux, use `--cad /path/to/occt-prefix` with a compatible `bin/DRAWEXE`, Tcl 8.6, Open CASCADE resources, Bubblewrap, prlimit and working user namespaces. STEP navigation also works without meshing. Slicer and CAD packages are separate installations.

```sh
target/release/pp-slicer --listen 127.0.0.1:8182 --data "$HOME/.printpartner-slicing" \
  --token-file "$HOME/.printpartner-slicer-token" --executable /usr/bin/prusa-slicer
```

## Engineering and evidence

See [product decisions](docs/plan.md), [workflow coverage and limits](docs/coverage.md) and [the inspection workload](docs/workload.md). The database uses SQLite WAL and a replayable journal. Accepted records, receipts and assets commit together. Each command supplies a request ID and the revision the user saw. Exact retries return the prior receipt. Reusing an ID for different content or changing a stale draft is refused. External actions use separate local records. A restart cannot automatically resend a print.

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --release --locked --bins
bash tools/verify-ui.sh
bash tools/image.sh printpartner-next:local
bash tests/container.sh printpartner-next:local
```

Browser checks use Node, Playwright and Chrome. Make Playwright available through Node resolution and set `PP_CHROME` to an absolute Chrome executable. Set `PP_EVIDENCE` for synthetic screenshots, `PP_CAD_PREFIX` for the optional CAD run and `PP_PRUSA` for the real slicer run. Tests report skipped external tools. They create private temporary workshops and simulated devices on loopback. On the shared development host use `fleet-slot --` for builds and suites and `fleet-slot --all --` for benchmarks.
