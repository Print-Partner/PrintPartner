# Desktop app

`pp-desktop` is the Print Partner desktop app. It is a Tauri window and tray around the Rust core. This page will cover install, the data location, logs and network sharing. Most of it is a stub until the desktop milestone lands.

## Platforms

macOS ships first. Windows and Linux ship before 1.0. CI will build and test the app on all three (GRE-632).

## Behavior today

- Closing the window hides it to the tray. The core keeps running.
- The tray has Show Print Partner, Open in browser, the service status, View logs, Reveal log folder, Restart service, Open data folder, **Share on network** with the line that shows the shared address, Connect to another install… and Quit. On macOS, Open at login sits just before Quit. A [Connected app](#connected-app) has its own, shorter tray.
- In the Rust-only runtime (a `desktop_rebuild` build with `PP_DESKTOP_REBUILD` set to `1` or `true`), the tray also has **Back up now** after Open data folder. It makes a full backup with the native archive writer and saves it in your Downloads folder as `print-partner-backup.tar.gz`, or `print-partner-backup (1).tar.gz` and so on when that name is taken. It never replaces a file. While it runs, the item reads *Backing up…* and is disabled. A dialog then shows the saved path, or "Backup failed" with a fixed reason. Without a Downloads folder it reports a failure. Quit chosen during a backup does not quit: it asks you to choose Quit again after the backup finishes. The Node compatibility runtime is retired; **Back up now** is shown when `CoreHandle::offline_backup()` returns `Some` in the Rust-only runtime. See [Tray backup](storage.md#tray-backup).
- Quit waits for the core to shut down before the process exits.
- The default data directory is `~/.print-partner`. See [Storage](storage.md) and [Own install](#own-install).
- The web view gets no native commands. Navigation stays on the core's loopback origin, and popups are denied.

[pp-desktop/README.md](../rust/crates/pp-desktop/README.md) describes how to run the development app. [ADR 0005](adr/0005-desktop-product-identity.md) records the product identity.

## Own install

An own install is the desktop app with its own data directory on that computer. It is not a [Connected app](#connected-app): it has no `connected-app.json`, so it remembers no other install's address, and it does not need a Docker install to be running. GRE-1678 covers macOS and Linux; GRE-1680 covers Windows.

- **Runtime.** The app starts the Rust core in the same process (`CoreRuntime::start_for_launcher`). It needs a `desktop_rebuild` build and `PP_DESKTOP_REBUILD=1` in the environment; without either it shows "Print Partner could not start". No Node process runs. The bundle still ships Node and the compatibility server, because the stage measures them.
- **Screens.** `rust/scripts/stage-desktop.py` ships the replacement UI when `web/apps/ui/dist` is built (`npm --prefix web run build --workspace @print-partner/ui`), and the core serves it. Its output reports `"replacement_ui": true`. A stage built without it serves the old UI.
- **Data.** `~/.print-partner` (`%USERPROFILE%\.print-partner` on Windows) holds the database, files, logs and the `.pp-rust-owned.json` marker. A new or empty directory starts a new library. The app refuses a Node-era directory that has no marker ([Storage](storage.md#ownership-marker-decision)).
- **First run.** A new library shows "Set up Print Partner". Enter an email and a password, choose Create account, and Today opens. After Quit and a second launch the same library opens at Today, or at sign-in if the session ended.
- **Network.** The core listens on loopback only. [Share on network](#share-on-network) is a separate switch in the tray, off by default.
- **Printers.** A new library has no printers, so nothing can be sent. A send always needs an explicit user action.

Run it from a checkout, on macOS or Linux, with Node 24.21.0 and `npm --prefix web ci` done:

```sh
mkdir -p "$HOME/pp-own-install"
PP_DEV_NODE="$(node -p process.execPath)" PP_DEV_DATA="$HOME/pp-own-install" bash rust/scripts/desktop-dev.sh
```

That is a debug build with its data in `PP_DEV_DATA`. Quit from the tray and run the command again to reopen the same library. For the packaged app, build the stage with the replacement UI, package with `--features desktop_rebuild` ([Linux package](#linux-package); `rust/scripts/desktop-bundle.sh` on macOS), and launch it with the switch set. The packaged app uses `~/.print-partner`:

```sh
PP_DESKTOP_REBUILD=1 "rust/target/release/bundle/macos/Print Partner.app/Contents/MacOS/pp-desktop"   # macOS
PP_DESKTOP_REBUILD=1 pp-desktop                                                                       # Linux, .deb installed
```

On Windows, run the same steps as `desktop-dev.sh` from PowerShell at the checkout root, with Node 24.21.0 and Python 3 on `PATH`:

```powershell
npm --prefix web ci
$env:VITE_PRINT_PARTNER_DESKTOP = '1'; npm --prefix web run build; Remove-Item Env:VITE_PRINT_PARTNER_DESKTOP
npm --prefix web run build --workspace '@print-partner/ui'
$stage = Join-Path $env:TEMP 'pp-stage\runtime'
python rust/scripts/stage-desktop.py --web web --node (Get-Command node).Source --output $stage --commit (git rev-parse HEAD)
$env:PP_DESKTOP_RELEASE_MANIFEST = Join-Path $stage 'bundle-manifest.json'
cargo build --manifest-path rust/Cargo.toml --locked -p pp-desktop --features desktop_rebuild
$env:PP_DESKTOP_REBUILD = '1'
rust\target\debug\pp-desktop.exe --dev-stage $stage --data (Join-Path $HOME 'pp-own-install')
```

`stage-desktop.py` takes the official Windows `node.exe` (a PE executable) only on a Windows host and stages it as `bin\node.exe`. npm's workspace links on Windows are junctions; the stage recreates each as a relative directory symlink, or as a junction when Windows refuses symlinks without Developer Mode.

CI builds the Windows binary (`desktop (windows)`). `rust (windows tests)` runs the own install's launcher start and the Share on network tests on Windows (GRE-1680 rows). It then stages with the runner's Node 24.21.0, builds `pp-desktop` against that stage, and runs `rust/scripts/own-install-launch.py`. That script launches the own install twice on a new data directory with `--test-exit-seconds`. Each launch must hide the window to the tray, show it again, and exit 0 with a clean shutdown proof. The second launch must find the first launch's ownership marker, and no `share-on-network.json` may be written. Creating the owner account and reaching Today need a person, since there is no Windows packaged smoke yet, so that step is still a manual check on a real Windows computer.

A double-click launch has no `PP_DESKTOP_REBUILD` and does not start. Turning the switch on for the desktop app is a separate decision ([Desktop rebuild flag](desktop-rebuild.md)); signing and installers are out of scope for GRE-1678 and GRE-1680. If an unsigned Windows build will not launch, that is a signing decision (GRE-1108), not a workaround to choose here.

The packaged smoke's `own-install` scenario checks this on Linux and macOS: no data directory, the owner account, Today, quit, reopen, Today again with the same marker and owner account, and no `connected-app.json` after either launch ([Packaged-app smoke](development/packaged-smoke.md#scenarios)).

## Linux WebKitGTK

On Linux, WebKitGTK's DMABUF renderer fails or blanks on several GPU driver and compositor combinations. In a `desktop_rebuild` build with `PP_DESKTOP_REBUILD` set to `1` or `true`, `pp-desktop` sets `WEBKIT_DISABLE_DMABUF_RENDERER=1` during single-threaded startup before Tokio or GTK/WebKitGTK starts, only when the user has not already set `WEBKIT_DISABLE_DMABUF_RENDERER` (GRE-1112). Any user-supplied value, including `0` or an empty string, is kept untouched and never logged. When the shell applies the default, it writes a redacted `webkitgtk_env_applied` event to `core.log`. Builds without `desktop_rebuild` and runs without `PP_DESKTOP_REBUILD=1` or `true` do not touch the variable.

The replacement UI renders managed Plate previews as inline SVG with a text equivalent rather than WebGL, and keeps Three.js out of its initial import graph; see [Managed Plates and local slicer handoff](product/ui-ux-target/production.md#managed-plates-and-local-slicer-handoff-gre-1990).

CI runs Linux WebKitGTK checks under `xvfb-run` with software rendering (`libgl1-mesa-dri` / `LIBGL_ALWAYS_SOFTWARE=1`), which stays enabled in CI for deterministic headless runs. Software rendering in CI does not certify hardware GPUs; hardware-GPU Linux verification is recorded on a real Linux GPU host.

## Linux package

`rust/scripts/desktop-deb.sh` builds the Linux `.deb` from a completed stage, the way `desktop-bundle.sh` builds the macOS app. Both take `PP_TAURI` for the Tauri CLI command and pass extra arguments such as `--features desktop_rebuild` to `tauri build`:

```sh
npm --prefix web run build --workspace @print-partner/ui   # optional: the stage then ships the replacement UI
python3 rust/scripts/stage-desktop.py --web web --node /path/to/node-v24.21.0 --output /tmp/pp-stage --commit "$(git rev-parse HEAD)"
PP_DESKTOP_STAGE=/tmp/pp-stage rust/scripts/desktop-deb.sh   # add --features desktop_rebuild for the rebuild build
```

`PP_TAURI` names the Tauri CLI command and defaults to `cargo tauri`; use tauri-cli 2.12.1. The package lands in `${CARGO_TARGET_DIR:-rust/target}/release/bundle/deb`; the helper refuses `--target`, `--debug` and `--profile`, which would move it. The helper runs `tauri build --bundles deb`, then `assemble-linux-deb.py`. Tauri's deb bundler skips symlinks in `bundle.resources`, so the raw package lacks the four workspace links the bundle manifest lists (`web/node_modules/@print-partner/{contracts,domain,server,web}`), and the installed app then fails resource verification with `desktop_startup_failed: core_startup`. The assembler unpacks the `.deb`, refuses it unless its `desktop-runtime` tree equals the stage except for exactly those links (the top-level entries come from the stage's `bundle-config.json` mapping; files are compared by SHA-256 and mode, directories by mode, links by target; stage modes are first normalized the way Tauri's bundler writes them: directories 0755, files 0755 when owner-executable, else 0644), adds them with 0755 parent directories, rebuilds the `.deb` in place with root ownership, and checks the rebuilt tree equals the stage. The package installs `usr/bin/pp-desktop` and the runtime under `usr/lib/Print Partner/desktop-runtime`. Its tests run with `python3 rust/scripts/assemble-linux-deb.py --self-test`.

## Connected app

A Connected app is the desktop app pointed at another install, such as a Docker install ([glossary](../GLOSSARY.md)). It remembers the address and shows that install's screens. It starts no core and no Node child, opens no data directory, and holds no printers or offline copy. Installs never sync.

Connect:

1. Choose **Connect to another install…** in the tray, or start the app with `--connect`. The tray item waits for a running backup, saves the choice, shuts the core down and starts the app again. `--connect` always opens the address form, filled with the remembered address if there is one. It works when this computer's own install cannot start or the desktop shows no tray, and it saves nothing until an address connects.
2. Type the install's address, for example `http://192.168.1.20:8080`. Without a scheme the app uses `http`. `https` addresses are accepted. An address with sign-in details (`user:pass@host`) is refused.
3. The app opens a TCP connection to the address, for at most 3 seconds, and sends nothing. If something answers, it saves the address and opens the install. If not, the form says so and nothing is saved.

A [Docker install](docker.md#connect-the-desktop-app) lets a new window in only through a sign-in link. Paste the whole link into the address form instead of the bare address. The app opens the link once and remembers only the address.

What the app remembers is one file, `connected-app.json`, in the app's configuration folder: `~/.config/com.poitee.printpartner` on Linux (or under `XDG_CONFIG_HOME`), `~/Library/Application Support/com.poitee.printpartner` on macOS, and `%APPDATA%\com.poitee.printpartner` on Windows. It holds the address, for example `{"version":1,"address":"http://192.168.1.20:8080"}`. It never holds a sign-in link, token, cookie or password. The web view keeps the install's cookies in its own profile, as a browser does.

While that file exists the app is a Connected app:

- Quit and reopen: the window opens on the remembered address. The title shows it.
- **The install is stopped or unreachable:** the app shows the address form with "Nothing answered at …". It does not open this computer's own install in its place, and it creates no data directory.
- **The file is damaged or unreadable:** the app shows the empty address form. It does not fall back to this computer's own install.
- Navigation stays on the install's origin, popups are denied, the web view gets no native commands, and downloads from the install land in Downloads under the [same rules](../rust/crates/pp-desktop/README.md) as the own install.

The tray has Show Print Partner, **Change address…**, **Use this computer's own install** and Quit. Change address shows the form with the current address; the remembered address changes only when another one connects. Use this computer's own install deletes the file and starts the app again on its own data directory. A Connected app has no service status, logs, data folder or backup items, because it owns none of them, and no Share on network switch.

Limits today:

- A Docker install keeps window admission in memory and sends it as a session cookie. After the app quits or the server restarts, the window reaches the remembered address but the install answers `401 Desktop session required` until you paste a new sign-in link through **Change address…** or `--connect`. Removing that step needs a change to the Docker install's admission, which this app does not make.
- Two Connected app windows can run at once; single-instance focus belongs to a data directory, and a Connected app has none. If both save an address at the same moment, the file holds one of the two whole addresses: the one saved last.
- Open at login is not offered in the Connected app's tray.
- A Connected app writes no log file, because logs live in a data directory. Its failures go to stderr as fixed codes.

## Share on network

**Share on network** is a check item in the tray of an own install on macOS, Linux and Windows. It is off on a new install, and no other device can reach the app. Choose it to share: the app first asks `Share on your home network?`, because sharing is plain HTTP with no encryption, and does nothing unless you choose **Share over plain HTTP**. The line under the item then reads `Shared at http://<this computer's home-network address>:8080`, and a phone, tablet or other computer on the same home network opens that address and signs in or enters a pairing code. It shows this install's own library. Choose it again to stop; the line reads `Not shared on the network`.

The app listens only on this computer's private home-network address (`192.168.x.x`, `10.x.x.x` or `172.16.x.x` to `172.31.x.x`) and refuses devices from outside the home network. A computer with no such address cannot share. The app remembers the choice in `share-on-network.json` in the data directory and shares again at the next start. If the choice cannot be saved, the dialog and the tray line say whether the next start will share. It refuses to share until a password or a pairing code exists.

On Windows (GRE-1680) the question is a Windows message box with **OK** and **Cancel**, because a message box cannot name its buttons; its last line reads `Choose OK to share over plain HTTP. Cancel changes nothing.` Cancel is the default, so Enter and Escape both cancel. The first time Print Partner listens, Windows Security may ask whether to allow it: allow it on private networks. Windows Defender Firewall blocks it on a network Windows calls Public, so set the home network to Private in Settings > Network & internet. The dialog after sharing turns on says both. See [Network sharing](network-sharing.md#share-on-network-switch-gre-1679) for ports, failures and what a network device is allowed to do. A [Connected app](#connected-app) has no such switch: it shares nothing, and the install it shows decides who gets in.

## To be written

- Install and update steps for each OS.
- Data location for each OS, and how to move it.
- Where logs live and how to read them.
- Settings, autostart and the first-run wizard.
- Crash reporting, which is opt-in and off by default.

## Evidence for desktop changes

A PR that changes the desktop app attaches captures from the real app built at the PR head. [Gate evidence](contributing/gate-evidence.md#desktop-and-tray-capture) describes the steps.
