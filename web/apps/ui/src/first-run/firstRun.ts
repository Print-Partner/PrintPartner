import type {
  FarmPrinterList,
  FirstRunStatus,
  ProfileList,
  SourceList,
} from "@print-partner/rust-client";
import { readCore } from "../core/rust";

export type FirstRunStepId = "data" | "sharing" | "printer" | "plate";

export interface FirstRunStepMeta {
  readonly id: FirstRunStepId;
  readonly title: string;
}

/** Ordered steps in the authenticated `/first-run` setup wizard. */
export const FIRST_RUN_STEPS: readonly FirstRunStepMeta[] = [
  { id: "data", title: "Your data" },
  { id: "sharing", title: "Sharing is off" },
  { id: "printer", title: "Printer probe" },
  { id: "plate", title: "First plate" },
] as const;

/** Authenticated read of the installation's first-run data and listener status. */
export const firstRunQuery = {
  queryKey: ["core", "first-run"],
  queryFn: ({ signal }: { signal: AbortSignal }) => readCore("readFirstRun", {}, signal),
  retry: false,
} as const;

/** Saved printer list for the optional first-run printer step; fails without blocking the wizard. */
export const firstRunPrintersQuery = {
  queryKey: ["core", "printers"],
  queryFn: ({ signal }: { signal: AbortSignal }) => readCore("listPrinters", {}, signal),
  retry: false,
} as const;

/** Safe allowlisted parser for the `?step=` query parameter, defaulting to `"data"`. */
export function parseFirstRunStep(raw: string | null): FirstRunStepId {
  switch (raw) {
    case "data":
    case "sharing":
    case "printer":
    case "plate":
      return raw;
    default:
      return "data";
  }
}

/** Formats an imported byte total using binary units (B, KiB, MiB, GiB, TiB). */
export function formatImportBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return "0 B";
  if (bytes < 1024) return `${Math.round(bytes)} B`;
  const units = ["KiB", "MiB", "GiB", "TiB"] as const;
  let value = bytes / 1024;
  let unitIndex = 0;
  while (value >= 1024 && unitIndex < units.length - 1) {
    value /= 1024;
    unitIndex += 1;
  }
  const rounded = value >= 100 ? Math.round(value) : Math.round(value * 10) / 10;
  return `${rounded} ${units[unitIndex]}`;
}

type Source = SourceList["sources"][number];
type Build = ProfileList["profiles"][number];
type Printer = FarmPrinterList["printers"][number];

export interface DeriveFirstRunInput {
  status: FirstRunStatus;
  sources?: readonly Source[];
  builds?: readonly Build[];
  printers?: readonly Printer[];
}

export interface DerivedStepState {
  readonly statusLabel: string;
  readonly ready: boolean;
}

export interface DerivedFirstRunState {
  readonly data: {
    readonly imported: boolean;
    readonly statusLabel: string;
  };
  readonly sharing: {
    readonly sharingOff: boolean;
    readonly explicitListener: boolean;
    readonly statusLabel: string;
  };
  readonly printer: {
    readonly configuredCount: number;
    readonly statusLabel: string;
  };
  readonly plate: {
    readonly complete: boolean;
    readonly sourceCount: number;
    readonly buildCount: number;
    readonly firstBuildId: number | null;
    readonly firstBuildName: string | null;
    readonly statusLabel: string;
  };
  readonly steps: Record<FirstRunStepId, DerivedStepState>;
}

/**
 * Derives first-run step completion and status labels strictly from live backend and library
 * contents. No browser preference or local flag is ever consulted.
 */
export function deriveFirstRunState({
  status,
  sources = [],
  builds = [],
  printers = [],
}: DeriveFirstRunInput): DerivedFirstRunState {
  const imported = status.data_state === "imported" && status.import_summary !== null;
  const dataLabel = imported
    ? "Verified Node import"
    : status.data_state === "imported"
      ? "Imported folder"
      : "Fresh folder";

  const sharingLabel = !status.sharing_off
    ? "Sharing enabled"
    : status.explicit_listener
      ? "Off (explicit listener)"
      : "Off (loopback)";

  const configuredCount = printers.length;
  const printerLabel = configuredCount === 0 ? "Optional" : `${configuredCount} configured`;

  const sourceCount = sources.length;
  const buildCount = builds.length;
  const plateComplete = sourceCount > 0 && buildCount > 0;
  const plateLabel = plateComplete
    ? "Ready"
    : sourceCount === 0
      ? "Needs a Source"
      : "Needs a Build";

  return {
    data: {
      imported,
      statusLabel: dataLabel,
    },
    sharing: {
      sharingOff: status.sharing_off,
      explicitListener: status.explicit_listener,
      statusLabel: sharingLabel,
    },
    printer: {
      configuredCount,
      statusLabel: printerLabel,
    },
    plate: {
      complete: plateComplete,
      sourceCount,
      buildCount,
      firstBuildId: builds[0]?.id ?? null,
      firstBuildName: builds[0]?.name ?? null,
      statusLabel: plateLabel,
    },
    steps: {
      data: { statusLabel: dataLabel, ready: true },
      sharing: { statusLabel: sharingLabel, ready: status.sharing_off },
      printer: { statusLabel: printerLabel, ready: configuredCount > 0 },
      plate: { statusLabel: plateLabel, ready: plateComplete },
    },
  };
}
