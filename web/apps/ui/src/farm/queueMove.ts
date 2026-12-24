import type { BulkMoveReceipt, FarmPrinterList, PrinterConfig } from "@print-partner/rust-client";
import { CoreError } from "../core/client";
import { filled } from "../core/filament";
import { readCore } from "../core/rust";
import type { QueuedSend } from "../core/sendQueue";
import { reason } from "../core/writes";

type FarmPrinter = FarmPrinterList["printers"][number];

/**
 * `GET /api/v2/printers` once, for each printer's model, integration and loaded slots. The
 * Farm's state after that comes from `/ws/printers`, so this read never polls.
 */
export const printersQuery = {
  queryKey: ["core", "printers"],
  queryFn: ({ signal }: { signal: AbortSignal }) => readCore("listPrinters", {}, signal),
  staleTime: Infinity,
} as const;

/** `GET /api/v2/printers/{id}`: the model and bed size a move's profile check compares. */
export const printerConfigQuery = (id: string) => ({
  queryKey: ["core", "printer", id],
  queryFn: ({ signal }: { signal: AbortSignal }) => readCore("readPrinter", { id }, signal),
});

/** Why a selected plate stays where it is. The first three are the core's own skip reasons. */
export type Skip = BulkMoveReceipt["skipped"][number]["reason"] | "wrong_filament" | "same_printer";

const SKIP_WORDS: Record<Skip, string> = {
  profile_mismatch: "profile mismatch",
  not_queued: "no longer queued",
  not_found: "no longer in the queue",
  wrong_filament: "wrong filament loaded",
  same_printer: "already on this printer",
};

/**
 * The core's profile rule without the slicer preset, which no read reports: model (trimmed,
 * any case) and bed width, depth and height. The core still checks the preset on the move.
 */
const profileKey = (c: PrinterConfig) =>
  [c.model.trim().toLowerCase(), c.bed_width_mm, c.bed_depth_mm, c.bed_height_mm].join("|");

export type Verdict = {
  /** The plates to send to the core; the rest are listed in `held`. */
  movable: string[];
  held: { id: string; reason: Skip }[];
};

/**
 * Which selected plates a target printer can take. A fact that was never recorded (a printer
 * config that could not be read, a plate's filament, the target's loaded slots) never holds a
 * plate back: the core decides the profile, and an unknown filament is not guessed.
 */
export function verdictFor(
  items: readonly QueuedSend[],
  target: FarmPrinter,
  configs: ReadonlyMap<string, PrinterConfig>,
  filamentOf: ReadonlyMap<string, string>,
): Verdict {
  const targetConfig = configs.get(target.id);
  const loaded = new Set(target.loaded_filaments.flatMap((s) => filled(s.filament_color_id) ?? []));
  const verdict: Verdict = { movable: [], held: [] };
  for (const item of items) {
    const source = configs.get(item.printer_id);
    const filament = filamentOf.get(item.id);
    let reason: Skip | null = null;
    if (item.printer_id === target.id) reason = "same_printer";
    else if (source && targetConfig && profileKey(source) !== profileKey(targetConfig))
      reason = "profile_mismatch";
    else if (filament && loaded.size > 0 && !loaded.has(filament)) reason = "wrong_filament";
    if (reason) verdict.held.push({ id: item.id, reason });
    else verdict.movable.push(item.id);
  }
  return verdict;
}

export const isConflict = (error: Error) =>
  error instanceof CoreError && error.code === "version_changed";

/**
 * What to say when the core refused a change: `what` names the plates and the place. It tells of
 * one try, because an earlier try of the same can still have moved them.
 */
export const notMoved = (what: string, error: Error) =>
  isConflict(error)
    ? `The core refused to move ${what}, because the queue changed since it was loaded. Reload the queue and try again.`
    : `The core refused to move ${what}: ${reason(error)}`;

export const plates = (n: number) => `${n} ${n === 1 ? "plate" : "plates"}`;

/** "a.gcode, b.gcode and 3 more plates". */
export function fileNames(items: readonly Pick<QueuedSend, "filename">[]): string {
  const [first, second, ...rest] = items.map(({ filename }) => filename);
  if (!first || !second) return first ?? "";
  if (rest.length === 0) return `${first} and ${second}`;
  return `${first}, ${second} and ${rest.length} more ${rest.length === 1 ? "plate" : "plates"}`;
}

/** "2 profile mismatch, 1 wrong filament loaded", or the bare reason when there is one kind. */
function skipWords(skips: readonly { reason: Skip }[]): string {
  const counts = new Map<Skip, number>();
  for (const { reason } of skips) counts.set(reason, (counts.get(reason) ?? 0) + 1);
  if (counts.size === 1) return SKIP_WORDS[skips[0]!.reason];
  return [...counts].map(([reason, n]) => `${n} ${SKIP_WORDS[reason]}`).join(", ");
}

/** Why a printer cannot take any selected plate, or what part of the selection it leaves. */
export function verdictWords(verdict: Verdict, selected: number): string | null {
  if (verdict.held.length === 0) return null;
  if (verdict.movable.length === 0) return `Cannot take these plates: ${skipWords(verdict.held)}.`;
  return `Takes ${verdict.movable.length} of ${plates(selected)}; ${skipWords(verdict.held)}.`;
}

/** "Moved 1 plate to Core One 1 (1 skipped: profile mismatch)". */
export function moveSummary(
  receipt: BulkMoveReceipt,
  held: readonly { reason: Skip }[],
  printer: string,
): string {
  const skipped = [...held, ...receipt.skipped];
  const moved = `Moved ${plates(receipt.moved.length)} to ${printer}`;
  return skipped.length === 0
    ? `${moved}.`
    : `${moved} (${skipped.length} skipped: ${skipWords(skipped)}).`;
}
