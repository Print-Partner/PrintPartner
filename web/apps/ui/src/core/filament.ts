import type { FarmPrinterList } from "@print-partner/rust-client";

/**
 * Loaded filament slots as the core reports them, for every screen that reads them (Today's
 * Tonight list, a Build's filament warnings). Pure: a fact the core omits stays null.
 */

type LoadedFilament = FarmPrinterList["printers"][number]["loaded_filaments"][number];

/** One loaded slot on the target printer. */
export interface LoadedSlot {
  slot: number;
  /** Null when the printer reports the slot without a filament. */
  filamentId: string | null;
  label: string;
  material: string | null;
  color: string | null;
  /** The loaded spool's name, such as `S-11`, when the core reports it. */
  spoolName: string | null;
  /** The loaded spool's remaining grams, when the core reports them. */
  remainingGrams: number | null;
}

/** A text fact from the core, trimmed; blank, whitespace, omitted and null all become null. */
export const filled = (text: string | null | undefined): string | null => text?.trim() || null;

/** A slot as the core reports it; each fact the core omits stays null, never guessed. */
export const slotFromCore = (loaded: LoadedFilament): LoadedSlot => ({
  slot: loaded.slot,
  filamentId: loaded.filament_color_id,
  label: loaded.label,
  material: filled(loaded.material),
  color: filled(loaded.color_hex),
  spoolName: filled(loaded.spool_name),
  remainingGrams: loaded.remaining_grams ?? null,
});

/**
 * The loaded slot that holds `filamentId`, when several do: a slot with unknown grams first,
 * since it might hold enough, so no light-spool or run-out claim rests on a sibling; else the
 * slot with the most grams. Null when no slot holds it.
 */
export function loadedSlotFor(
  loaded: readonly LoadedSlot[],
  filamentId: string,
): LoadedSlot | null {
  const holding = loaded.filter((s) => s.filamentId === filamentId);
  const unknown = holding.find((s) => s.remainingGrams === null);
  if (unknown) return unknown;
  return holding.reduce<LoadedSlot | null>(
    (best, s) => (best && best.remainingGrams! >= s.remainingGrams! ? best : s),
    null,
  );
}
