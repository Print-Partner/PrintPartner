import type { ScheduleView } from "@print-partner/rust-client";

type BlockKind = ScheduleView["printers"][number]["blocks"][number]["kind"];

/** Shown for every plate detail the core does not record. */
export const NOT_RECORDED = "Not recorded";

/** "A", "A and B", "A, B and C". */
export const listWords = (words: readonly string[]) =>
  words.length < 2 ? words.join("") : `${words.slice(0, -1).join(", ")} and ${words.at(-1)}`;

export const plural = (n: number, one: string) => `${n} ${n === 1 ? one : `${one}s`}`;

export const KIND_WORDS: Record<BlockKind, string> = {
  active: "Printing",
  bed_to_clear: "Bed to clear",
  queued: "Queued",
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
