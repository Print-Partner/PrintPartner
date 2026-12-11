/**
 * The destinations from docs/product/ui-ux-target.md (Information architecture).
 * The rail, the `G` shortcuts, the palette and the shortcut list all read this list.
 */
export interface Destination {
  label: string;
  path: string;
  /** The key pressed after `G`. */
  key: string;
  /** What the screen holds once its slice lands. */
  holds: string;
  /** What the current screen lets the user do. */
  help: string;
}

export const DESTINATIONS: readonly Destination[] = [
  {
    help: "See ranked tasks, printer status and open Builds",
    label: "Today",
    path: "/today",
    key: "t",
    holds: "the pulse line, the hero task, ranked tasks and open Build cards",
  },
  {
    label: "Builds",
    path: "/builds",
    key: "b",
    holds: "the Builds list and each Build workspace",
    help: "Create a Build from a Library Source, or open one to review its Plan, check off printed units or read its History",
  },
  {
    label: "Farm",
    path: "/farm",
    key: "f",
    holds: "printers, the queue and the farm log",
    help: "See printers, the queue and the farm log when the Farm module is on",
  },
  {
    label: "Schedule",
    path: "/schedule",
    key: "s",
    holds: "each printer's timeline of plates: the print, the bed to clear and queued sends",
    help: "See each printer's print, bed to clear and queued sends, and expand a plate for its parts, filament and times",
  },
  {
    help: "Add a Source, upload a ZIP or sync it, and see its files and thumbnails",
    label: "Library",
    path: "/library",
    key: "l",
    holds: "Library Sources, files, thumbnails, import, sync and revisions",
  },
  {
    help: "Check Modules and their availability, and make, download or restore a whole-installation backup",
    label: "Settings",
    path: "/settings",
    key: ",",
    holds: "modules, integrations, sharing, devices and backups",
  },
  {
    label: "Board",
    path: "/board",
    key: "n",
    holds: "private Build notes with links to their Builds",
    help: "Read and add private notes linked to your Builds",
  },
];

/** How a destination's shortcut is written in the UI, for example "G T" or "G ,". */
export const shortcutLabel = (d: Destination) => `G ${d.key.toUpperCase()}`;
