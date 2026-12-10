# Farm printers UI target

[UI and UX target](../ui-ux-target.md) owns the shared design rules.
This page owns this feature's contracts and delivery slices.

## Contracts

Status terms and the Rust-only rule are defined in the [contract overview](../ui-ux-target.md#contracts-the-ui-needs).

| Need | Contract | Status |
| --- | --- | --- |
| Printers | `GET /api/v2/printers` | Exists in Rust behind `desktop_rebuild` (GRE-1125): Moonraker and PrusaLink observed; Bambu reads as Manual until it has a Rust status watcher (GRE-362). See [Farm reads](../../farm-reads.md) |
| Printer stream | `GET /ws/printers` | Rust behind `desktop_rebuild` (GRE-1014, [Printer stream](../../printer-stream.md)) |
| Send queue | `GET /api/v2/printer-send-queue` | Rust behind `desktop_rebuild` (GRE-1125, [Send queue](../../send-queue.md)) |

## Send queue (GRE-1948)

Farm shows sends from all Builds below the printer table while the Farm Module
is on. The queue lists each Build, file, printer and [send state](production.md#production-tab-gre-1486),
including Outcome unknown. Removed sends are hidden. An assigned Build links to
its Production tab, where the operator can act on the send. When a name is
unavailable, the queue shows the Build or printer ID. A send without a Build
has no Production link.

The queue reads again every three seconds while a send is Sending. It has its
own empty and read-error states so printer status stays visible.

### Queue filters (GRE-1010, GRE-1028)

Above the queue, four filter buttons narrow it: Build, Printer, Kit and Order.
Each is a button that opens a menu of its values with their counts, not a
select. Filters combine, and the count reads, for example, "3 of 6 plates".

- **Kit** is the Library Source on each Build's base layer, read from the
  stored layers (`GET /api/v2/plans/{id}/layers`) the first time the Kit menu
  opens. It never reads the printer stream. Builds with no base Source, and
  sends with no Build, are grouped as "No kit".
- **Order** reads only the Build's `order_number` field, trimmed. It never
  parses Build names. Builds without one, and sends with no Build, are grouped
  as "No order".

Each active filter shows as a chip with its own clear button, and "Clear
filters" resets them all. Clearing moves focus to the filter's button, so focus
stays on the filter row. Each change is announced once in a polite live region
with the new count, such as "Filter printer Trident. 3 of 6 plates." Filters are
view settings held in the screen: they make no write and never go on any undo
history, and they reset when the screen is left.

## Delivery slices

Numbers preserve the [product build order](../ui-ux-target.md#build-order); Linear owns execution state.

Annex K3 and Micron printers need no preset or catalog entry. Each connects
through a Moonraker integration and shows one state like any other Moonraker
printer. Its model is the free text entered in Settings > Printers, shown under
the printer name. GRE-1097 delivered this; `Farm.test.tsx` covers it (GRE-2205).

| # | Slice | Usable result |
| --- | --- | --- |
| 3 | Farm printers with honest states and the live pulse line | See every printer, including Annex K3 and Micron |
