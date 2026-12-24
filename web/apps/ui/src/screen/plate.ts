import type { ScheduleView } from "@print-partner/rust-client";

type SchedulePrinter = ScheduleView["printers"][number];
type ScheduleBlock = SchedulePrinter["blocks"][number];

/** Shown for every plate detail the core does not record. */
export const NOT_RECORDED = "Not recorded";

/** "A", "A and B", "A, B and C". */
export const listWords = (words: readonly string[]) =>
  words.length < 2 ? words.join("") : `${words.slice(0, -1).join(", ")} and ${words.at(-1)}`;

export const plural = (n: number, one: string) => `${n} ${n === 1 ? one : `${one}s`}`;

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
