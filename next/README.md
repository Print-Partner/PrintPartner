# Print Partner Next

Use this workshop to plan a kit and track each physical copy through printing, inspection, reprints and assembly. It is a separate Rust application for one maker. Every client uses the same Rust host and embedded browser interface. You can run it on its own or open a window connected to an existing host.

This is an unsigned development build. Give it a new, private data directory. It has its own file format. Keep previous installations and their data separate. No conversion, live switchover, account service or printer setup runs on first use.

## Open a workshop

Build from this directory with a recent Rust toolchain, Cargo, a C compiler and CMake. Development used Rust 1.100.1 on x86-64 Linux. The application has no Node runtime or frontend build step.

```sh
cargo build --release --locked --bins
target/release/printpartner-next --desktop --data "$HOME/.printpartner-next"
```

Desktop opens a dedicated Chromium profile. Give `--browser /absolute/path/to/chromium` or set `PP_NEXT_BROWSER` if auto-detection misses the browser. On Linux the desktop uses Secret Service via `/usr/bin/secret-tool` for integration credentials. Headless connections use private files. Keep the same launch mode for a given workshop.

Closing the window normally stops the local host. On a Linux desktop with a StatusNotifier tray, **Settings → Launch options** can keep it running. Use the tray to reopen the window or quit. If the browser asks you to sign in again, **Launch options** and **Share on network** wait for the owner. Hiding the window or choosing another tray item cancels the request. Sharing still needs confirmation. You can enable launch at login separately. The generated entry points at this executable and workshop. Turn that option off before moving the program. **Open in browser** creates a one-use link. Keep that link private.

For a browser on the same computer, omit `--desktop`. The default is a loopback address on an available port. On first use, open the private `Open.html` in the data directory to set the owner password. Treat it as a private setup link. Use `--listen 127.0.0.1:8181` for a stable local address. Keep this process running while using the app.

To connect the desktop window to a running workshop, use

```sh
target/release/printpartner-next --desktop --connect http://127.0.0.1:8181
```

Connected mode remembers the address and keeps a separate browser profile per origin. Only the host opens a database. A non-loopback origin requires HTTPS. A second writer cannot open the same workshop. When the host is unavailable, retry or change the address. Use `--desktop --choose` for the chooser or `--desktop --local` to forget the target and return to local work.

**Settings → Network sharing** starts a second listener on a selected private IPv4 address. It starts off. You can enable local announcements separately. For HTTPS, launch with `--desktop --lan-cert /path/chain.pem --lan-key /path/key.pem`. Use a certificate trusted by the client devices for that address. Without a certificate you must explicitly accept the risks of unencrypted HTTP. Check the address and port shown by the host, then try the address from another device. **Paired devices** provides an address QR code and a separate one-use pairing code. Stopping sharing closes the shared connections. Revoke any device that should lose access permanently.

## Try it without a printer

1. Select **Try the example**. The Kestrel build has 24 required pieces, eight already verified, including two fitted.
2. Select **Check pieces**, mark Gantry corner 2 for reprint, choose **Rest good** and save. The total becomes 11. Reload, find that same corner and select **Undo** to return to eight.
3. In **Plan** change a quantity. The draft saves separately. Review changed files, carried credit, missing requirements and any copies that would retire. The accepted build stays available. A fitted copy must come out of Assembly before it can retire.
4. In **Batches**, split the remaining pieces into groups. In **Production**, arrange a plate, pin a part or export a pack. Printing elsewhere works too. Checking a piece off does not require a batch or printer.
5. To plan a real kit in an empty workshop, use **New build** and **Add files**, or start from **Library**. Choose files in each layer. Resolve overlapping slots, set quantities, colors, materials and pending decisions. Use **Save preset** to reuse chosen settings on another build.
6. Turn on **Orders** in **Settings → Preferences** to see name, customer, order number and due date together. Customer requests stay separate. Choose a home screen and decide which optional tools appear. Visibility and communication are separate settings.

Use Ctrl or Command + K for search, G then B for Builds, G then T for Today, G then N for all build notes, G then comma for Settings, and N for a new build. Under **History → All build notes**, search for a build or phrase. Select a build name to focus that exact note. In Bench, F fills a part, a digit picks a quantity, P opens the plate picker and Shift-click selects a range. **Help and shortcuts** is available from the header.

## Check a plan against Google Sheets

1. Add the models to **Plan**. A filename ending in `_x4` or `_x4_6mm` suggests four copies. Check the kit list before accepting. Kits can use different counts for the same STL.
2. Choose **Compare sheet**. Paste cells or choose a UTF-8 CSV or TSV file. Include **Part** and **Quantity**. Optionally include **Folder** and **Color**. Without headers, use the filename, count and optional role in that order. For example, paste the following rows.

   ```csv
   Part,Quantity,Color
   Frame/clip.stl,4,Primary
   [a]_idler_x4_6mm.stl,1,Alternate
   ```

3. Choose **Compare parts**. Check the rows individually, even if the total stays the same. Combined counts for repeated files start unchecked. **Edit rows** lets you correct the input. Missing or ambiguous rows stay out of the proposed changes.
4. Choose **Apply selected** to save a draft. Use **Review plan** to check the impact on completed copies before accepting. Comparing a sheet never checks off parts or adds files.

Include a folder when two models share a filename. Matching ignores case and accepts names without the STL extension. If you need both variants in one build, edit one part and choose **Use file path as a separate slot**. If you only need one, choose **Keep this** for that part.

Primary means Body and Alternate means Accent. A blank role keeps the current choice. A role change updates the default color and preserves a custom color or an assigned spool. Use up to 4,096 rows and 64 columns in a file of at most 1 MiB. The workshop compares the supplied cells without signing into Google or storing the sheet.

## Plan across builds

Open **All production** to see work across the workshop. Filter by printer or choose **Needs attention**. To start there each time, set **Settings → Preferences → Start page**. A printer report offers a match for review. Check the physical copies in Bench before counting them.

**Export → Group by filename** sorts the chosen copies by Milo suffix or your own rules. Preview the folders, correct exceptions and save the rules for this build. Use **Settings → Slicer profiles** to sync local profiles or create a workshop process. From a plate, choose **Slice** to hand it to a desktop app or run the configured service. A finished service job can go straight to queue review.

See the [production guide](docs/production.md) for setup, limits and examples. Version 0.4 upgrades the workshop to schema 4 on open. Back up the prior version and try the upgrade on a stopped copy. Earlier versions refuse the upgraded copy.

## Bring in an earlier workshop

Keep the original installation and an untouched full backup. Work with a separate copy made while the previous app was stopped, or a full version 1 or 2 `.tar.gz` backup. In a fresh workshop go to **Settings → Import previous workshop** and choose the archive. Review counts and warnings before confirming. A database-only backup cannot supply your models.

The command line can inspect a directory or archive. Rerun with the exact digest from the report and a new destination to import. A changed input requires another inspection.

```sh
bin=target/release/printpartner-next
copy=/path/to/stopped-copy
"$bin" --import-legacy "$copy"
# Set digest to the value you reviewed in that report.
"$bin" --import-legacy "$copy" --confirm-import "$digest" --data "$HOME/.printpartner-next-import"
"$bin" --desktop --local --data "$HOME/.printpartner-next-import"
```

Compare the build list, a draft, verified and fitted copies, print history and plates with the original. Inspect placement and printer dimensions before any further use. See [what transfers](docs/coverage.md#bringing-in-previous-work). If a source is missing or its identity is unclear, recover the original snapshot and inspect the copy again. Leave the old workshop intact.

## Watch a project folder

Add the source in **Library** first. Open it and copy its suggested `--watch` argument. Restart the local host with that argument for each chosen folder, for example `--watch 'source-7=/home/maker/models'`. Leave hidden files and links out of the folder. Review additions, changes and removals in Library. Publishing checks the files again and creates a revision. Review and accept the revision in each affected build. Remove the launch argument to stop monitoring.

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
  --tmpfs /tmp:rw,nosuid,nodev,noexec,size=512m \
  -p 127.0.0.1:8181:8080 \
  -v "$HOME/.printpartner-next-server:/data" \
  -v "$HOME/.printpartner-initial-password:/bootstrap:ro" \
  -e PP_NEXT_PASSWORD_FILE=/bootstrap -e PP_NEXT_ORIGIN=http://127.0.0.1:8181 \
  printpartner-next:local
```

Open [the local workshop](http://127.0.0.1:8181). The host requires its configured Host and origin. Keep any remote deployment behind an owner-managed HTTPS proxy that preserves Host and streams events. For example, keep a loopback listener on the host, supply `--share --public-origin https://workshop.example` and configure the proxy separately. No remote access or proxy is set up by this project.

If local DNS finds printers but Bambu LAN stays empty in the container, see [Bambu discovery in Docker on Linux](docs/discovery.md#bambu-discovery-in-docker-on-linux). The desktop launcher can also listen on the LAN directly.

## Optional tools

- To [find printers on your network](docs/discovery.md), enable Farm in **Settings** and choose **Farm → Find all printers**. PrusaLink, Klipper with Moonraker, and Bambu LAN run together. Use **Find by name or address** for a single device. For a discovered H2D, choose the dual- or single-nozzle planning volume. Confirm the usable dimensions and nozzle diameter, then use **Save address only** to keep communication off. Existing printers have the same search under **Connection**.
- [Daily work and Farm](docs/farm.md) explains next steps, room layouts, maintenance reminders, the activity report, printer alerts and private camera snapshots.
- Use **Farm** for manual printer profiles first. Enable communication separately under **Settings**. Review the destination, mode and file before every send. Upload only is the default. **Upload and start print** can move a real machine. A timeout means the outcome is unknown. Check the printer and its history, then reconcile. Never resend to test a connection.
- **Inventory and notifications** supports Spoolman consumption review and optional destinations. **Delivery log** records unknown outcomes. Home Assistant and Bambu LAN connections read status. The latter requires one public printer CA certificate in PEM format, a serial and an access code. The certificate must support verification at the printer IP.
- **Settings → Codex** connects the [local Linux plugin](docs/codex.md) for this sign-in. Check remaining copies, compare a kit sheet or propose an edit. Only an owner can decide these proposals in Print Partner.
- **Issue assistant key** creates a bearer key for `/mcp`. An authenticated assistant can stage proposals. Inspect them under **Review proposals** and authorize only the intended change. A draft still needs plan acceptance. Give the key only to a client you trust to confirm changes. A browser session alone cannot call MCP.
- **Local slicer** uses `--desktop --slicer /absolute/path/to/executable` to open a reviewed 3MF in OrcaSlicer, Bambu Studio or PrusaSlicer. Repeat `--slicer` to choose among several installed apps. For automated slicing run the separate optional utility below and configure its loopback address and token under **Slicing**. Use a private token file of at least 32 characters. The operator chooses the executable and optional `--profile` INI. Check the resulting G-code against your machine and material. The service has no printer connection.
- For STEP mesh previews on Linux, use `--cad /path/to/occt-prefix` with a compatible `bin/DRAWEXE`, Tcl 8.6, Open CASCADE resources, Bubblewrap, prlimit and working user namespaces. STEP navigation also works without meshing. Slicer and CAD packages are separate installations.

```sh
target/release/pp-slicer --listen 127.0.0.1:8182 --data "$HOME/.printpartner-slicing" \
  --token-file "$HOME/.printpartner-slicer-token" --executable /usr/bin/prusa-slicer
```

## Package identity and updates

Run `printpartner-next --identity` to read the tag, platform, architecture and supported Next database schemas. Back up before upgrading. Quit the desktop and tray first. Use separate application and data directories. An older executable may refuse an upgraded workshop. Restore the pre-upgrade backup to a fresh directory for rollback.

`tools/arch.sh` builds a Linux package with a desktop entry from a tested executable. It needs the project license one level above this directory. It never installs the package. The ZIP tooling works from a native build on the target system.

```sh
python3 tools/release.py build target/release/printpartner-next workshop.zip --commit "$(git rev-parse HEAD)" > release.json
python3 tools/release.py verify workshop.zip --channel development --trust publisher.pem --signature release.sig
python3 tools/release.py activate workshop.zip --channel development --trust publisher.pem --signature release.sig --root "$HOME/.local/printpartner-app"
python3 tools/release.py launch "$HOME/.local/printpartner-app"
```

Use Python 3.11 or newer and OpenSSL 3. The last three commands require a publisher-signed package. Use a separately trusted public PEM and the raw, detached Ed25519 signature of the exact `release.json` bytes. For a development bundle, use its direct launcher. The offline installer checks the publisher, channel, version, platform, schema and file hashes before switching versions. For an update, add `--data /path/to/stopped-workshop` to `activate`. It locks the existing workshop, tests recovery from a copy, saves an archive under `recovery/` and tests the candidate on an empty workshop. Keep each installation root paired with one workshop.

The [release guide](docs/release.md) covers the explicit stable and beta download command, troubleshooting, package checks and platform limits. No automatic downloads or background updates run. The [update tests](tests/release.py) use disposable signatures and private workshops.

## Engineering and evidence

See [product decisions](docs/plan.md), [the 0.2 plan](docs/continuation.md), [workflow coverage and limits](docs/coverage.md) and [the inspection workload](docs/workload.md). The database uses SQLite WAL and a replayable journal. Accepted records, receipts and assets commit together. Each command supplies a request ID and the revision the user saw. Exact retries return the prior receipt. Reusing an ID for different content or changing a stale draft is refused. External actions use separate local records. A restart cannot automatically resend a print.

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --release --locked --bins
bash tools/verify-ui.sh
bash tools/verify-discovery.sh # Linux, isolated Bambu announcements
bash tools/image.sh printpartner-next:local
bash tests/container.sh printpartner-next:local
```

Browser checks use Node, Playwright and Chrome. Make Playwright available through Node resolution and set `PP_CHROME` to an absolute Chrome executable. Set `PP_PREVIOUS_BINARY` for an upgrade check, `PP_EVIDENCE` for synthetic screenshots, `PP_CAD_PREFIX` for the optional CAD run and `PP_PRUSA` for the real slicer run. Run `python3 -B tests/release.py target/release/printpartner-next` with OpenSSL for package checks. On Linux, `python3 -B tests/tray.py` uses a private D-Bus and requires dbus-next, Playwright and Chrome. Tests report skipped external tools. They create private temporary workshops and simulated devices on loopback. On the shared development host use `fleet-slot --` for builds and suites and `fleet-slot --all --` for benchmarks.
