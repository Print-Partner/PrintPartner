# Find printers on a local network

## From Farm

1. As the owner, enable Farm in **Settings → Connections**. Open **Farm → Find all printers**. One click starts three searches. Results appear as each finishes. **Close search** cancels the remaining requests.
2. Check the source next to each address. **Local DNS** can list an offline machine. **mDNS** and **Bambu SSDP** indicate a service announcement. No result authenticates the printer. Compare the address with its screen before choosing **Use address**.
3. For one printer, choose **Find by name or address** on Farm, **Enter name or address** in the search, or **Connection** on an existing profile. Select the driver and type a short hostname such as `studio-xl`. This checks just that name. You can also enter a known numeric address.
4. With the hostname blank, **Search** (or **Find printers** on an existing connection) repeats discovery for just the selected driver. Review the address and edit the port if necessary.
5. **Check address** is optional. It contacts one PrusaLink or Moonraker address without credentials. Skip it to review a printer without contacting the device.
6. For a new printer, choose **Review printer**. Check the name, model, usable bed size and nozzle. **Save printer** adds a planning profile with communication off. Canceling before this step leaves Farm unchanged.
7. On the connection screen, **Cancel** keeps just the profile. **Save address only** stores a new address on this host with communication off. Leave the sign-in fields empty for that option. **Save and enable** allows polling. Bambu requires the serial, trusted LAN certificate and access code to enable status.

A single matching factory name can suggest a CORE One, CORE One L, XL, MK4, MK3.5 or MINI. The editable dimensions come from PrusaSlicer's Prusa Research profiles (2.4.14). Conflicting DNS names or an unknown model leave the dimensions blank. If the printer did not report a nozzle size, the editor starts at 0.4 mm. Confirm the installed nozzle before routing work.

If a Bambu printer [announces model code `O1D`](https://forum.bambulab.com/t/how-does-the-lan-only-mode-works/179605/3), **Review printer** suggests Bambu Lab H2D. **Planning volume** starts with the area both nozzles can reach. Use [Bambu Lab’s H2D specifications](https://bambulab.com/en-us/h2d/tech-specs) to check the dimensions.

| Planning volume | Width × depth × height |
| --- | --- |
| Dual nozzle | 300 × 320 × 320 mm |
| Single nozzle | 325 × 320 × 325 mm |

The total span of both nozzles exceeds the area either nozzle can reach. Choose a mode for the intended work, then adjust any dimension and confirm the installed nozzle diameter. Only the resulting dimensions and nozzle diameter go into the profile. Changing the address clears the suggestion. A name containing “H2D” alone, a DNS result or conflicting model announcements leave the size blank.

An owner can repeat discovery if a router assigns a different address. Until you save, the previous address stays in place. An address in use by another printer shows the saved name. If a saved connection is unavailable, discovery still shows suggestions and warns that it could not check every address. Close the dialog to discard an unsaved choice. No lookup starts a job.

## What discovery checks

| Driver | Automatic search | Default port |
| --- | --- | --- |
| PrusaLink | Listens for `_prusalink._tcp` and looks up [Prusa factory names](https://github.com/prusa3d/Prusa-Firmware-Buddy/blob/cf37f497cc034886fbd0d87f95111f624ae99c1c/src/common/config.h#L15-L32) such as `prusa-core-one` and `prusa-xl`. | 80 |
| Klipper with Moonraker | Listens for `_moonraker._tcp`. Add short names on the host for machines that do not advertise. | 7125 |
| Bambu LAN | Listens for Bambu printer announcements on UDP 1990 and 2021 for up to 12 seconds. | 8883 for TLS status |

The Bambu listener follows the passive discovery approach in [Bambu Lab's Fleet Hub white paper, section 3.1.1](https://portal.bblmw.com/fleet-hub/wb76oog4i8k/files/Fleet%20Hub%20Technical%20White%20Paper%20EN%20v1.0.pdf#page=14) and the [published printer announcement example](https://forum.bambulab.com/t/use-ssdp-standards/7173). It accepts live printer announcements when the private IPv4 sender and advertised address agree. Only the display name, recognized model and endpoint are used for setup. The listener discards the serial and other device fields. It sends no requests to Bambu printers. If a port is busy, the other listener can still return results.

An empty group means the search found no matching address during that window. A printer may be silent, on another network, or behind a container bridge or firewall that does not pass local broadcasts. Try the name or address on the printer itself. Only a saved and enabled connection permits ongoing status checks.

### When DNS works but Bambu is empty

Check the machine running the workshop. A desktop connected to a remote workshop uses the server’s network. Local DNS can succeed while a firewall blocks incoming announcements.

1. Check that the printer and workshop host are on the same LAN and that the network passes broadcast and multicast traffic.
2. On the host, check inbound **UDP 1990 and 2021** for the printer subnet on its LAN interface. A successful socket bind does not prove that announcements reach it. Keep other interfaces and networks outside that allowance. Discovery requires no inbound TCP port or router port forwarding.
3. Repeat **Find all printers** and wait for the Bambu group to finish. Compare the listed address with the printer. If broadcasts cannot reach the host, use **Enter name or address**. An address alone does not establish identity, status or readiness.

### Bambu discovery in Docker on Linux

Try the desktop launcher on the same host first. If it sees the printer and the [standard Docker setup](../README.md#docker-on-the-same-computer) does not, the container bridge may be keeping LAN announcements out. To keep network isolation, use **Enter name or address** in the container.

For automatic discovery with a trusted local image, Docker Engine on Linux can use the host network. This gives the container access to the host's network interfaces. Keep the workshop web listener on loopback. Stop the previous container before opening the same workshop.

1. In the [Docker command](../README.md#docker-on-the-same-computer), replace the entire `-p 127.0.0.1:8181:8080` line with these options. Set the DNS address to the private resolver that knows your printer names.

   ```sh
   --network host --entrypoint /printpartner-next \
   -e PP_NEXT_LISTEN=127.0.0.1:8181 \
   -e PP_NEXT_PRINTER_DNS=192.168.1.1 \
   ```

2. Keep `PP_NEXT_ORIGIN=http://127.0.0.1:8181` and the data mount. Use the initialization password file only on first launch. If you change the port, change it in both listen and origin settings. The image normally listens on all container interfaces, so always supply the loopback override with host networking.
3. Open the local workshop and choose **Farm → Find all printers**. Look for **Bambu SSDP**. If the other groups report that local DNS is unavailable, check the resolver address. A container can see the systemd stub address without access to the host's upstream resolver file. Add any [optional printer names](#host-setup) on the container.

## What a status check reads

The host accepts a numeric local HTTP or HTTPS address with no path, credentials, query or fragment. The editor validates it locally. A separate **Check address** request has a six-second limit. It follows no redirects, sends no stored key and makes no changes to the profile, queue or status history.

- [PrusaLink](https://github.com/prusa3d/Prusa-Link-Web/blob/125a944432817d0d7f4b213cca656370f32374c6/spec/openapi.yaml) reads `/api/v1/status`. On a recognized reply it requests `/api/version` and `/api/v1/info` for the firmware or API version and nozzle diameter.
- [Moonraker](https://moonraker.readthedocs.io/en/latest/external_api/printer/) reads the print state and extruder settings through `/printer/objects/query`. On a recognized reply it asks `/printer/info` for the software version.

A login prompt means a service answered. Verify the machine before providing credentials. Missing metadata leaves the status visible. If the response doesn't match the selected driver, check the type and port. For an unreachable address, check power, the address and the host's network.

## Host setup

No Nmap, administrator access or separate discovery service is required. The Rust host looks up IPv4 records through its configured private or loopback DNS servers. On Linux with the systemd-resolved stub, it reads the upstream list in `/run/systemd/resolve/resolv.conf`. Only short names are queried. Search domains are omitted. Results are limited to private IPv4 addresses. DNS servers can forward requests according to their own policy.

If the workshop runs in a container or on a host with several networks, select the DNS server that knows your printer names. For example, add `--printer-dns 192.168.1.1` to the host command or set `PP_NEXT_PRINTER_DNS=192.168.1.1` in the container. Use your own resolver’s private IPv4 address. An optional port follows the address. This setting affects printer discovery only. When you enable launch at login, the desktop keeps this DNS setting in the startup entry. A connected desktop uses the workshop host's network.

Automatic discovery can include up to 16 additional short names. Repeat `--printer-name` on the workshop host, or set `PP_NEXT_PRINTER_NAMES` to a comma-separated list. These names are optional, persist in the desktop login entry if enabled, and go to the configured resolver only when searching the matching driver. Use the driver keys `moonraker`, `prusa_link` and `bambu`.

```sh
./printpartner-next --printer-name moonraker=studio --printer-name bambu=bench
```

Use only names you trust the local DNS resolver to handle. Do not put passwords, serials or access codes in this list.

## Design and checks

A search belongs to the owner of an enabled Farm. A candidate is a private IPv4 address and port, with a label and the source of the suggestion. A local DNS name can stay in the router after a printer goes offline. Keep lookup separate from a status check and from saving a connection. Keep the chosen numeric address so a later DNS change cannot redirect a queued job or a stored key.

DNS and mDNS have a four-second budget. Bambu listens concurrently for up to 12 seconds. Duplicate announcements and DNS results at one endpoint merge within a driver. A failure in one group leaves other results available. The host checks owner access and the Farm setting again before returning results.

On Linux, run `bash tools/verify-discovery.sh` after the optimized build. The [combined search test](../tests/find-all.cjs) uses Bubblewrap, iproute2 and capsh to create an isolated network with only loopback. It sends simulated Bambu advertisements inside that network. It checks concurrent responses, cancellation, a busy port, mobile layout, both H2D volumes, manual edits and an address saved with communication off across a restart. Use the same Chrome and Playwright setup as the [other browser checks](../README.md#engineering-and-evidence).

The [discovery tests](../tests/discovery.cjs) exercise saved profiles, expired access, canceled requests and a login challenge. The [empty Farm test](../tests/setup.cjs) uses a disposable DNS server and HTTP fixtures to check review, restart, status, timeout, missing metadata, wrong replies and disabled communication. The [resolver tests](../src/devices/discovery/tests.rs) cover partial results and overlapping mDNS and DNS names.
