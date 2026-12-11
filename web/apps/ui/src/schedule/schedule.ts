import type { ScheduleView } from "@print-partner/rust-client";
import { readCore } from "../core/rust";
import { listWords, NOT_RECORDED, plural } from "../screen/plate";

export type SchedulePrinter = ScheduleView["printers"][number];
export type ScheduleBlock = SchedulePrinter["blocks"][number];

/** `GET /api/v2/schedule`, read again every 30 seconds while the screen is open. */
export const scheduleQuery = {
  queryKey: ["core", "schedule"],
  queryFn: ({ signal }: { signal: AbortSignal }) => readCore("readSchedule", {}, signal),
  refetchInterval: 30_000,
} as const;

const KIND_WORDS: Record<ScheduleBlock["kind"], string> = {
  active: "Printing",
  bed_to_clear: "Bed to clear",
  queued: "Queued",
};

/** The block's kind in words; an active print on a paused printer reads Paused, as its status does. */
export const kindWords = (printer: SchedulePrinter, block: ScheduleBlock) =>
  block.kind === "active" && printer.state.execution === "paused"
    ? "Paused"
    : KIND_WORDS[block.kind];

const HEX_COLOR = /^#(?:[0-9a-f]{3,4}|[0-9a-f]{6}|[0-9a-f]{8})$/i;

/** A CSS colour for the swatch: only a well-formed hex colour, otherwise none. */
export const swatchColor = (hex: string | null) => {
  const text = hex?.trim();
  return text && HEX_COLOR.test(text) ? text : null;
};

/** The filament's catalog label, else its recorded colour, else Not recorded. */
export const filamentText = (block: ScheduleBlock) =>
  block.filament_label?.trim() || block.color_hex?.trim() || NOT_RECORDED;

/** Whether the Schedule still lists the block with this key. */
export const hasBlock = (view: ScheduleView, key: string) =>
  view.printers.some((p) => p.blocks.some((b) => blockKey(p, b) === key));

/** A key unique across the whole Schedule: block IDs are unique per printer. */
export const blockKey = (printer: SchedulePrinter, block: ScheduleBlock) =>
  `${printer.printer_id}:${block.id}`;

export const when = (at: string | null) => {
  if (!at) return NOT_RECORDED;
  const date = new Date(at);
  return Number.isNaN(date.getTime())
    ? NOT_RECORDED
    : date.toLocaleString("en-US", { dateStyle: "medium", timeStyle: "short" });
};

/** A slicer time in hours and minutes; under a minute reads in seconds. */
export function durationText(seconds: number | null): string {
  if (seconds === null) return NOT_RECORDED;
  if (seconds < 60) return `${seconds} s`;
  const minutes = Math.round(seconds / 60);
  const h = Math.floor(minutes / 60);
  const m = minutes % 60;
  if (h === 0) return `${m} min`;
  return m === 0 ? `${h} h` : `${h} h ${m} min`;
}

/**
 * The bar's text and accessible name: "Plate N · % · printer · start to end". N counts the
 * printer's blocks from 1; a value the core did not record reads as such, never a guess.
 */
export const blockSummary = (printer: SchedulePrinter, block: ScheduleBlock) =>
  [
    `Plate ${block.ordinal + 1}`,
    block.progress_percent === null ? "Progress not recorded" : `${block.progress_percent}%`,
    printer.printer_name,
    `${when(block.started_at)} to ${when(block.estimated_end_at)}`,
  ].join(" · ");

/**
 * The bar's share of its printer's known print time, as a flex weight. Null when the core
 * has no time for this block, so the bar keeps a fixed minimum width and claims no length.
 */
export function barWeight(printer: SchedulePrinter, block: ScheduleBlock): number | null {
  // A time of 0 or less is no time: it claims no length, alone or beside others.
  const seconds = (b: ScheduleBlock) => Math.max(0, b.estimated_duration_seconds ?? 0);
  if (seconds(block) === 0) return null;
  const total = printer.blocks.reduce((sum, b) => sum + seconds(b), 0);
  return Math.max(1, Math.round((seconds(block) / total) * 100));
}

/** One line per Part: its file name and the unit numbers on this plate, counted from 1. */
export const partLines = (block: ScheduleBlock) =>
  block.parts.map((part) => {
    const numbers = part.unit_indices.map((i) => String(i + 1));
    const name = part.filename ?? `Part ${part.part_id}`;
    const units =
      numbers.length === 0
        ? "no units recorded"
        : `${numbers.length === 1 ? "unit" : "units"} ${listWords(numbers)}`;
    return { id: part.part_id, text: `${name}: ${units}` };
  });

export const partsText = (block: ScheduleBlock) =>
  block.parts.length === 0 ? NOT_RECORDED : plural(block.parts.length, "part");

export const gramsText = (block: ScheduleBlock) =>
  block.grams === null
    ? NOT_RECORDED
    : `${block.grams} g${block.grams_basis ? ` (${block.grams_basis})` : ""}`;
