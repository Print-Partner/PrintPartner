# App frame and settings UI target

[UI and UX target](../ui-ux-target.md) owns the shared design rules.
This page owns this feature's contracts and delivery slices.

## Contracts

Status terms and the Rust-only rule are defined in the [contract overview](../ui-ux-target.md#contracts-the-ui-needs).

| Need | Contract | Status |
| --- | --- | --- |
| Jobs and progress | `GET /api/v1/jobs`, `/ws/jobs/{id}` | Exists |
| Health with module flags | `GET /health` `modules` list with off reason (Rust-only mode) | Exists. The replacement Settings screen (`/settings`, GRE-1336) lists each Module, on or off, with its off reason. Module changes use `PUT /api/v2/modules/{module}` with confirmation and refresh the shared core reads. The Printers section lists, adds and deletes printers. The Integrations section lists saved integrations without secrets and carries the Bambu certificate pin row with Reset certificate (GRE-1338, [Settings Integrations](../settings-integrations.md)). The Backups section creates a whole-installation backup and shows its name, time, size and SHA-256, downloads that backup bound to the shown SHA-256, and checks a backup file through the stage route, showing its time, app version and schema version and, after a confirmation dialog, replaces this installation with the checked backup through `restoreInstallation`; an answer that does not prove nothing changed keeps restore locked until a reload (GRE-1340, GRE-1865, [Backup and restore from Settings](../../storage.md#backup-and-restore-from-settings)). Sharing and devices pairs a device with a six-digit code and lists and revokes signed-in devices (GRE-2172, [Pairing and devices](../../pairing-and-devices.md)). See [Settings Modules](../settings-modules.md) and [Settings Printers](../settings-printers.md) |
| Domain events | one authenticated, resumable stream | New |

## Delivery slices

Numbers preserve the [product build order](../ui-ux-target.md#build-order); Linear owns execution state.

| # | Slice | Usable result |
| --- | --- | --- |
| 0 | Serve the authenticated Rust product entry point behind the flag | The replacement UI can reach Rust without Node fallback |
| 1 | Tokens, type, status descriptors, app frame and command palette | A real frame in all three webviews |
| 11 | Phone bench and Share on network pairing | Confirm beds from a phone |
| 12 | Native menus, notifications and tray | See alerts outside the window |
| 13 | First run, help, empty states and copy | Set up a new install and create the first Build |

## Point-of-use workflow help

`web/apps/ui/src/frame/workflowHelp.ts` holds the shared workflow guidance for sign-in and setup, Today, Plan changes (`planCopy.ts`), Checkoff (`P`, `F`, `0` to `9`, `Space`, `Shift`), Production and explicit Send, and global keyboard shortcuts (`destinations.ts`). `HelpDialog` renders all workflow sections alongside destinations, first-Build steps, and shortcut controls. `PointOfUseHelp` exposes the matching topic inline at the point of use on Sign-in, Setup, Today, Plan, Checkoff, and Production.
