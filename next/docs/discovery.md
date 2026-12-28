# Find printers on a local network

## From Farm

1. As the owner, enable Farm in **Settings → Connections**. Open **Farm → Find printers** and choose the connection type. You can start with an empty Farm. For a printer you already added, open its **Connection** instead.
2. For **PrusaLink**, leave **Local hostname** blank and select **Search** (or **Find printers** in an existing connection). The workshop host listens for mDNS printer announcements and asks local DNS for the [Prusa factory hostnames](https://github.com/prusa3d/Prusa-Firmware-Buddy/blob/cf37f497cc034886fbd0d87f95111f624ae99c1c/src/common/config.h#L15-L32), including `prusa-core-one` and `prusa-xl`. For **Moonraker**, an empty field checks mDNS.
3. To find a renamed printer, enter just its short DNS name, such as `studio-xl`. The search checks that name alone. For **Bambu LAN status**, enter a short name and select **Look up name**. DNS results use port 80 for PrusaLink, 7125 for Moonraker and 8883 for Bambu. Edit the port if your installation differs.
4. Check the source and address. **Local DNS** means the name resolved. **mDNS** means the printer service was advertised. Neither proves that the machine is online now. Two printers can share a factory name. Compare the address with the printer screen before choosing **Use address**.
5. **Check address** is optional. It contacts one PrusaLink or Moonraker address without credentials. Skip it to review a printer without contacting the device.
6. For a new printer, choose **Review printer**. Check the name, model, usable bed size and nozzle. **Save printer** adds a planning profile with communication off. Canceling before this step leaves Farm unchanged.
7. On the connection screen, **Cancel** keeps just the profile. **Save address only** stores a new address on this host with communication off. Leave the sign-in fields empty for that option. **Save and enable** allows polling. Bambu requires the serial, trusted LAN certificate and access code to enable status.

A single matching factory name can suggest a CORE One, CORE One L, XL, MK4, MK3.5 or MINI. The editable dimensions come from PrusaSlicer's Prusa Research profiles (2.4.14). Conflicting DNS names or an unknown model leave the dimensions blank. If the printer did not report a nozzle size, the editor starts at 0.4 mm. Confirm the installed nozzle before routing work.

An owner can repeat discovery if a router assigns a different address. Until you save, the previous address stays in place. An address in use by another printer shows the saved name. If a saved connection is unavailable, discovery still shows suggestions and warns that it could not check every address. Close the dialog to discard an unsaved choice. No lookup starts a job.

## What a status check reads

The host accepts a numeric local HTTP or HTTPS address with no path, credentials, query or fragment. The editor validates it locally. A separate **Check address** request has a six-second limit. It follows no redirects, sends no stored key and makes no changes to the profile, queue or status history.

- [PrusaLink](https://github.com/prusa3d/Prusa-Link-Web/blob/125a944432817d0d7f4b213cca656370f32374c6/spec/openapi.yaml) reads `/api/v1/status`. On a recognized reply it requests `/api/version` and `/api/v1/info` for the firmware or API version and nozzle diameter.
- [Moonraker](https://moonraker.readthedocs.io/en/latest/external_api/printer/) reads the print state and extruder settings through `/printer/objects/query`. On a recognized reply it asks `/printer/info` for the software version.

A login prompt means a service answered. Verify the machine before providing credentials. Missing metadata leaves the status visible. If the response doesn't match the selected driver, check the type and port. For an unreachable address, check power, the address and the host's network.

## Host setup

No Nmap, administrator access or separate discovery service is required. The Rust host looks up IPv4 records through its configured private or loopback DNS servers. On Linux with the systemd-resolved stub, it reads the upstream list in `/run/systemd/resolve/resolv.conf`. Only short names are queried. Search domains are omitted. Results are limited to private IPv4 addresses. DNS servers can forward requests according to their own policy.

If the workshop runs in a container or on a host with several networks, select the DNS server that knows your printer names. For example, add `--printer-dns 192.168.1.1` to the host command or set `PP_NEXT_PRINTER_DNS=192.168.1.1` in the container. Use your own resolver’s private IPv4 address. An optional port follows the address. This setting affects printer discovery only. When you enable launch at login, the desktop keeps this DNS setting in the startup entry. A connected desktop uses the workshop host's network.

If no results appear, confirm that the host can reach the printer network. A router may keep only one record per factory name, and multicast may be unavailable across network segments. You can still enter a known numeric address directly.

## Design and checks

A search belongs to the owner of an enabled Farm. A candidate is a private IPv4 address and port, with a label and the source of the suggestion. A local DNS name can stay in the router after a printer goes offline. Keep lookup separate from a status check and from saving a connection. Keep the chosen numeric address so a later DNS change cannot redirect a queued job or a stored key.

Run printer announcements and local DNS concurrently under one four-second budget. Use the host's configured private resolvers and short names. Keep a working result if the other source fails. Merge identical addresses, including the default HTTP port. Show whether the workshop already has the address. Offer a manual address when lookup fails.

The [discovery tests](../tests/discovery.cjs) exercise saved profiles, expired access, canceled requests and a login challenge. The [empty Farm test](../tests/setup.cjs) uses a disposable DNS server and HTTP fixtures to check review, restart, status, timeout, missing metadata, wrong replies and disabled communication. The [resolver tests](../src/devices/discovery/tests.rs) cover partial results and overlapping mDNS and DNS names.
