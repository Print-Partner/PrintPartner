# Find printers on a local network

## Design and checks

A search belongs to the owner of an enabled Farm. A candidate is a private IPv4 address and port, with a label and the source of the suggestion. A local DNS name can stay in the router after a printer goes offline. Keep lookup separate from a status check and from saving a connection. Keep the chosen numeric address so a later DNS change cannot redirect a queued job or a stored key.

Run printer announcements and local DNS concurrently under one four-second budget. Use the host's configured private resolvers and short names. Keep a working result if the other source fails. Merge identical addresses, including the default HTTP port. Show whether the workshop already has the address. Offer a manual address when lookup fails.

Check a real LAN where the system resolver misses the two factory names, a disposable DNS server, missing records, public replies, overlapping results, expired access, a closed dialog and a printer that requires a login. Confirm that discovery and choosing an address leave the queue and connection unchanged.
