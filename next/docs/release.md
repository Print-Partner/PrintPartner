# Desktop release work

Start with the 0.2.0 Linux development artifact at `073081840bb4d1dc2f66ba487ebe89002a3267d9`. Keep existing installations, system credentials, OS trust settings and real printers untouched. The [December decisions](https://app.notion.com/p/3f86dd30b69881709ad1d83a94e4cc2c) and desktop tickets define the checks. This is a private rehearsal. Chad controls signing identities, tags, public releases and cutover.

## Plan and failure cases

1. Keep one Rust binary for desktop and headless use. Read the package identity through `--identity`, health and Settings. Desktop tags must never match the Docker publishing trigger. Exercise both delivery channels with throwaway keys. Verify before execution.
2. Preserve the workshop if an update dies at any step. An in-place replacement can strand the only executable or partially upgrade the database. Instead prepare a new version alongside the old one. Require the owner to quit the active host, take its exclusive lock, snapshot a stopped workshop including SQLite sidecars, and verify recovery on a private copy before changing the active selector. Refuse changed payloads, incompatible schemas and partially staged installations. A health probe must never start the copy's integrations.
3. Check dedicated desktop cache behavior, browser cleanup, native package contents, graphics fallback and restart against the actual artifact. Keep browser storage for unrelated origins. A connected window cannot silently open a new local writer.
4. Exercise outage, slow-client, hide and wake paths on disposable simulators. Separate measured time from requested time. Short tests cannot fulfill [the 24-hour Mac gate](https://linear.app/greetz/issue/GRE-389). Compare two clean builds before claiming repeatability. Record what ran locally and what needs native hosts.

The production desktop channel locations follow the [project site](https://print-partner.github.io/PrintPartner/) under `updates/desktop/stable.json` and `updates/desktop/beta.json`. No production endpoints or credentials are provisioned by this work. The headless service uses Docker replacement with a retained volume and a separate pre-update backup. It never consumes a desktop channel.

## Updating one workshop

The owner supplies the trusted Ed25519 public PEM by a separate channel. Keep it outside the writable install directory. Python 3.11+, OpenSSL 3 and a current curl with HTTPS support are required for online updates. No public key ships with this rehearsal. The development files cannot select production channels.

1. Stop any slice or delivery and resolve uncertain external work with the printer or service. Export a full backup. Keep the original private data directory and its credential store available. Quit the window and tray or stop the headless server. A busy writer blocks activation.
2. For an offline installation, follow [Package identity and updates](../README.md#package-identity-and-updates). For an explicit channel update use the command below. Select the same channel and installation root each time. Add `--mirror /path/to/offline-directory` to use local signed files. The installer never contacts a printer during the trial.
3. The signed index binds each platform to an immutable tag, commit, schema range, size, package hash and signed release metadata. The client checks the detached index signature and signed version before requesting the ZIP. It derives the asset path from the repository, tag and platform. It checks the entire payload again before execution. Development, beta and stable installs use separate roots.
4. The new program tries the existing desktop and writer locks, copies SQLite and its recovery files and replays the copy. It creates a full transfer in `recovery/` and restores it to a separate empty directory. It compares the replayed state and library ID. Files are hashed during export and validated on restore. Only then can a fresh host on a temporary loopback port pass both health requests and replace `current.json`. Initial installation on an empty root can omit `--data`.
5. Start the selected version and check the real builds and history. The probe covers a fresh host. The first owner launch still needs to check the actual workshop and optional integrations. Backups exclude credentials, sessions and the host's private delivery records. A failed trial leaves the original selector usable. A power loss during the last filesystem sync can leave either complete selector. Inspect its version and the retained backups before proceeding. Never overwrite a workshop to roll back. Start the previous binary with a fresh directory and restore its verified compatible backup. Reconcile external effects separately.

```sh
python3 -B tools/channel.py stable --trust publisher.pem install --root /path/to/application --data /path/to/workshop
python3 -B tools/release.py launch /path/to/application --data /path/to/workshop
```

The independent server path uses the same Rust binary and one retained Docker volume. Stop the container, run `printpartner-next --prepare-update /private/pre-update.ppnext --data /stopped-volume </dev/null` using the verified replacement binary on a local volume, and check the archive. Keep the previous image digest. Run the replacement on the original volume only when ready to upgrade. Verify `/health/version`, authenticated builds and history. [The replacement test](../tests/container.sh) accepts `PP_PREVIOUS_IMAGE` and a new image argument. It uses two real containers and a disposable volume. No OS service is installed.

## Publisher inputs

Build with `PP_RELEASE_CHANNEL=stable` or `PP_RELEASE_CHANNEL=beta.1` for an isolated rehearsal. The default is development. Use separate directories. Set the desktop tag from `--identity`. The site paths are `updates/desktop/{stable,beta}.json` and the corresponding `.json.sig`. Packages go under the exact desktop tag in the Print-Partner/PrintPartner repository. The release ZIP name follows `PrintPartner-<desktop-tag>-<platform>-<architecture>.zip`. Do not publish a development artifact to those paths.

Create the ZIP on each native host and sign the exact embedded `release.json` bytes with the owner-controlled key. Use the native signed application on a Mac. Verify each package on its native host. Provide the index command with one `--pair ZIP SIGNATURE` per platform. For example, for one Linux build use

```sh
python3 -B tools/channel.py stable --trust publisher.pem index \
  --pair PrintPartner-desktop-v0.2.1-linux-x86_64.zip linux.sig > stable.json
```

The owner must sign the entire index separately. Keep `requireSignedVersion` true and preserve the publisher key across updates. The installer refuses key changes. Test with a private local mirror and both generations before any channel publication. The local tests sign disposable fixtures, including malformed ones. They never sign the distribution or alter system trust.

## Evidence to collect

- The manual [native workflow](../../.github/workflows/next-native-rehearsal.yml) targets Linux x64, macOS arm64 and x64, and Windows x64. It pins the Rust and Python versions, action revisions and Cargo lockfile. Each run builds the previous release and fresh development, stable and beta binaries, activates test packages, runs Rust checks and emits a development archive, file hashes, locked dependency list and provenance. It uses no production signing secrets. The platform images and system tool versions can change. Review provenance on each run.
- For Linux reproducibility run `bash tools/reproduce.sh /empty/directory` in a clean checkout with the locked dependencies cached. It builds the workshop, slicer adapter and [Codex client](codex.md) twice, each with a separate source and target directory. Set `SOURCE_DATE_EPOCH` to the commit epoch before calling `bash tools/linux.sh BINARY EMPTY_OUTPUT RUNTIME`. Use [AppImage type 2 runtime fedfad5](https://github.com/AppImage/type2-runtime/commit/fedfad51acc2860b2916a1eef32ba4a500ff31ef) for x86-64. The packager checks its SHA-256. Requirements include dpkg-deb, rpmbuild, mksquashfs with Zstandard, desktop-file-utils and makepkg. Bubblewrap fixes the Arch build directory in its metadata. Compare both output checksum files. Use `PP_BINARY=BINARY bash tests/packages.sh OUTPUT` to check bytes, signatures with a temporary key, desktop lifecycle and software rendering. This verifies extracted packages. Test the target distro and its dependencies separately.
- On the Mac run `bash tools/macos.sh BINARY EMPTY_OUTPUT --unsigned` for a development DMG. The owner-only `--sign` path needs `PP_DEVELOPER_ID` and `PP_NOTARY_PROFILE` referring to locally configured identities. It submits the app and disk image for notarization. Test both architectures, Gatekeeper, local network permission and Keychain on actual clean Macs before publication.
- On Windows the native workflow requires an MSVC build with `-C target-feature=+crt-static` and inspects imports. The [NSIS development installer](../tools/windows.nsi) takes absolute `BINARY` and `ARTIFACT` definitions and a `VERSION`. It uses a per-user versioned shortcut and leaves workshop files alone when uninstalled. Test on a fresh system without a redistributable, verify the OS signature and kill the host to check browser cleanup. Keep the firewall closed to inbound traffic for local use. Only configure sharing for the intended private network. Next uses local HTTP and file locks. It installs no named-pipe service.
- For the timed simulator run the following against a native binary. Use the normal [browser prerequisites](../README.md#engineering-and-evidence). The receipt path must be new. The harness checks one interrupted Spoolman charge, one interrupted printer upload and the reconciled terminal job after restart. Each cycle pauses a large download, disconnects the printer, switches the browser offline, freezes its page and suspends and resumes the Rust process. It records elapsed monotonic time, OS threads, open descriptors and resident memory. Limits above the initialized host are 12 threads, 24 descriptors and 64 MiB. These are regression budgets for this fixture. They do not measure async task counts or browser memory. Capture real tray hide, OS sleep/wake and native resource diagnostics separately. A short Linux run cannot close the 24-hour Mac gate.

```sh
PP_BINARY=/absolute/path/printpartner-next PP_CHROME=/absolute/path/to/chrome \
  PP_SOAK_SECONDS=86400 PP_SOAK_INTERVAL=10 PP_SOAK_RECEIPT=/private/soak.jsonl \
  node tests/services.cjs
```

No owner cutover, real device mutation, external release, tag or merge is part of this rehearsal.
