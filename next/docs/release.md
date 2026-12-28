# Desktop release work

Start with the 0.2.0 Linux development artifact at `073081840bb4d1dc2f66ba487ebe89002a3267d9`. Keep existing installations, system credentials, OS trust settings and real printers untouched. The [December decisions](https://app.notion.com/p/3f86dd30b69881709ad1d83a94e4cc2c) and desktop tickets define the checks. This is a private rehearsal. Chad controls signing identities, tags, public releases and cutover.

## Plan and failure cases

1. Keep one Rust binary for desktop and headless use. Read the package identity through `--identity`, health and Settings. Desktop tags must never match the Docker publishing trigger. Exercise both delivery channels with throwaway keys. Verify before execution.
2. Preserve the workshop if an update dies at any step. An in-place replacement can strand the only executable or partially upgrade the database. Instead prepare a new version alongside the old one. Require the owner to quit the active host, take its exclusive lock, snapshot a stopped workshop including SQLite sidecars, and verify recovery on a private copy before changing the active selector. Refuse changed payloads, incompatible schemas and partially staged installations. A health probe must never start the copy's integrations.
3. Check dedicated desktop cache behavior, browser cleanup, native package contents, graphics fallback and restart against the actual artifact. Keep browser storage for unrelated origins. A connected window cannot silently open a new local writer.
4. Exercise outage, slow-client, hide and wake paths on disposable simulators. Separate measured time from requested time. Short tests cannot fulfill [the 24-hour Mac gate](https://linear.app/greetz/issue/GRE-389). Compare two clean builds before claiming repeatability. Record what ran locally and what needs native hosts.

The production desktop channel locations follow the [project site](https://print-partner.github.io/PrintPartner/) under `updates/desktop/stable.json` and `updates/desktop/beta.json`. No production endpoints or credentials are provisioned by this work. The headless service uses Docker replacement with a retained volume and a separate pre-update backup. It never consumes a desktop channel.
