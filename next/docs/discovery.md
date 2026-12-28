# Find printers on a local network

## From Farm

1. In **Settings → Connections**, enable Farm. Add or edit a printer in **Farm** and choose a driver. Open **Connection** for that printer.
2. For **PrusaLink**, leave **Local hostname** blank and select **Find printers**. The workshop host listens for mDNS printer announcements and asks local DNS for the [Prusa factory hostnames](https://github.com/prusa3d/Prusa-Firmware-Buddy/blob/cf37f497cc034886fbd0d87f95111f624ae99c1c/src/common/config.h#L15-L32), including `prusa-core-one` and `prusa-xl`. For **Moonraker**, an empty field checks mDNS.
3. To find a renamed printer, enter just its short DNS name, such as `studio-xl`. The search checks that name alone. For **Bambu LAN status**, enter a short name and select **Look up name**. DNS results use port 80 for PrusaLink, 7125 for Moonraker and 8883 for Bambu. Edit the port if your installation differs.
4. Check the source and address. **Local DNS** means the name resolved. **mDNS** means the printer service was advertised. Neither proves that the machine is online now. Two printers can share a factory name. Compare the address with the printer screen before choosing **Use address**.
5. **Check address** on PrusaLink and Moonraker requests status without using credentials. A login prompt means that a service replied. Verify the destination before entering credentials. Only **Save and enable** changes the connection. Bambu still needs its trusted certificate, serial and access code.

An owner can repeat discovery if a router assigns a different address. Until you save, the previous address stays in place. An address in use by another printer shows the saved name. If a saved connection is unavailable, discovery still shows suggestions and warns that it could not check every address. Close the dialog to discard an unsaved choice. No lookup starts a job.

## Host setup

No Nmap, administrator access or separate discovery service is required. The Rust host looks up IPv4 records through its configured private or loopback DNS servers. On Linux with the systemd-resolved stub, it reads the upstream list in `/run/systemd/resolve/resolv.conf`. Only short names are queried. Search domains are omitted. Results are limited to private IPv4 addresses. DNS servers can forward requests according to their own policy.

If the workshop runs in a container or on a host with several networks, select the DNS server that knows your printer names. For example, add `--printer-dns 192.168.1.1` to the host command or set `PP_NEXT_PRINTER_DNS=192.168.1.1` in the container. Use your own resolver’s private IPv4 address. An optional port follows the address. This setting affects printer discovery only. When you enable launch at login, the desktop keeps this DNS setting in the startup entry. A connected desktop uses the workshop host's network.

If no results appear, confirm that the host can reach the printer network. A router may keep only one record per factory name, and multicast may be unavailable across network segments. You can still enter a known numeric address directly.

## Design and checks

A search belongs to the owner of an enabled Farm. A candidate is a private IPv4 address and port, with a label and the source of the suggestion. A local DNS name can stay in the router after a printer goes offline. Keep lookup separate from a status check and from saving a connection. Keep the chosen numeric address so a later DNS change cannot redirect a queued job or a stored key.

Run printer announcements and local DNS concurrently under one four-second budget. Use the host's configured private resolvers and short names. Keep a working result if the other source fails. Merge identical addresses, including the default HTTP port. Show whether the workshop already has the address. Offer a manual address when lookup fails.

Check a real LAN where the system resolver misses the two factory names, a disposable DNS server, missing records, public replies, overlapping results, expired access, a closed dialog and a printer that requires a login. Confirm that discovery and choosing an address leave the queue and connection unchanged.
