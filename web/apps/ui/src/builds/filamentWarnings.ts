import type { FarmPrinterList, FilamentShortfalls } from "@print-partner/rust-client";

/**
 * Filament warnings for a plate or Build (GRE-2213). Pure: it reads what the core reports and
 * never fills a gap with a number. A side the core does not report comes back as `unknown`.
 */

type LoadedFilament = FarmPrinterList["printers"][number]["loaded_filaments"][number];
type FilamentNeed = Extract<FilamentShortfalls, { kind: "ready" }>["filaments"][number];

/** What a plate or Build needs on one filament. */
export interface RequiredFilament {
  /** `filament_color_id`: a catalog color or `spoolman:{integration}:filament:{n}`. */
  filamentId: string;
  label: string;
  /** Material and color when the core records them apart from the ID; null when it does not. */
  material: string | null;
  color: string | null;
  /** Grams still needed when a print recorded them; null when not recorded. */
  gramsNeeded: number | null;
}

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

/** What Spoolman says about stock of the required filament. */
export type SpoolmanStock =
  | { kind: "off" }
  | { kind: "unknown"; reason: string }
  | { kind: "stock"; grams: number; spoolCount: number };

type LoadedUnknownReason = "no_printer" | "no_slots" | "slot_unreported";

export type FilamentWarning =
  | {
      kind: "wrong_loaded";
      /** What differs: the material, the color, or (when neither is recorded) the filament. */
      differs: "material" | "color" | "filament";
      required: RequiredFilament;
      loaded: LoadedSlot[];
    }
  | { kind: "loaded_unknown"; reason: LoadedUnknownReason }
  | { kind: "spool_light"; spool: string; remaining: number; needed: number }
  | { kind: "stock_short"; available: number; needed: number }
  | { kind: "spoolman_off" }
  | { kind: "stock_unknown"; reason: string };

export type RunOut =
  | { kind: "runs_out"; spool: string; percent: number }
  | { kind: "enough"; spool: string }
  | { kind: "unknown"; reason: string };

export interface FilamentCheck {
  required: RequiredFilament;
  /** The loaded slot holding the required filament, if any. */
  match: LoadedSlot | null;
  warnings: FilamentWarning[];
  runOut: RunOut;
  /** Whether stock actions (refresh stock, open Spoolman) make sense: only with stock read. */
  stockActions: boolean;
}

/** A slot as the core reports it; each fact the core omits stays null, never guessed. */
export const slotFromCore = (loaded: LoadedFilament): LoadedSlot => ({
  slot: loaded.slot,
  filamentId: loaded.filament_color_id,
  label: loaded.label,
  material: loaded.material ?? null,
  color: loaded.color_hex ?? null,
  spoolName: loaded.spool_name ?? null,
  remainingGrams: loaded.remaining_grams ?? null,
});

const spoolName = (slot: LoadedSlot) => slot.spoolName ?? `Slot ${slot.slot}`;

/** Materials and hex colors compare without case: `PLA` is `pla`, `#1A1A1A` is `#1a1a1a`. */
const same = (a: string, b: string) => a.trim().toLowerCase() === b.trim().toLowerCase();

/**
 * What every loaded slot gets wrong. Material wins when it is known on both sides and
 * differs in every slot; then color; else the filament, without saying which.
 */
function differs(
  required: RequiredFilament,
  loaded: LoadedSlot[],
): "material" | "color" | "filament" {
  const known = (pick: (s: LoadedSlot) => string | null, want: string | null) =>
    want !== null &&
    loaded.every((s) => {
      const got = pick(s);
      return got !== null && !same(got, want);
    });
  if (known((s) => s.material, required.material)) return "material";
  if (known((s) => s.color, required.color)) return "color";
  return "filament";
}

function loadedWarnings(
  required: RequiredFilament,
  loaded: LoadedSlot[] | null,
): { match: LoadedSlot | null; warnings: FilamentWarning[] } {
  if (loaded === null)
    return { match: null, warnings: [{ kind: "loaded_unknown", reason: "no_printer" }] };
  if (loaded.length === 0)
    return { match: null, warnings: [{ kind: "loaded_unknown", reason: "no_slots" }] };
  const match = loaded.find((s) => s.filamentId === required.filamentId) ?? null;
  if (match) return { match, warnings: [] };
  // A slot the printer reports without a filament could hold the right one.
  if (loaded.some((s) => s.filamentId === null)) {
    return { match: null, warnings: [{ kind: "loaded_unknown", reason: "slot_unreported" }] };
  }
  return {
    match: null,
    warnings: [{ kind: "wrong_loaded", differs: differs(required, loaded), required, loaded }],
  };
}

function runOutOf(
  required: RequiredFilament,
  match: LoadedSlot | null,
  stock: SpoolmanStock,
): RunOut {
  if (stock.kind === "off") return { kind: "unknown", reason: "Spoolman is off" };
  if (!match) return { kind: "unknown", reason: "the required filament is not known to be loaded" };
  if (match.remainingGrams === null) {
    return { kind: "unknown", reason: "the printer does not report the loaded spool's grams" };
  }
  if (required.gramsNeeded === null || required.gramsNeeded === 0) {
    return { kind: "unknown", reason: "no print has recorded the grams this needs" };
  }
  if (match.remainingGrams >= required.gramsNeeded)
    return { kind: "enough", spool: spoolName(match) };
  return {
    kind: "runs_out",
    spool: spoolName(match),
    percent: Math.floor((match.remainingGrams / required.gramsNeeded) * 100),
  };
}

/** Checks one required filament against the loaded slots (null: no printer known) and Spoolman. */
export function checkFilament(
  required: RequiredFilament,
  loaded: LoadedSlot[] | null,
  stock: SpoolmanStock,
): FilamentCheck {
  const { match, warnings } = loadedWarnings(required, loaded);
  const needed = required.gramsNeeded;
  if (match && match.remainingGrams !== null && needed !== null && match.remainingGrams < needed) {
    warnings.push({
      kind: "spool_light",
      spool: spoolName(match),
      remaining: match.remainingGrams,
      needed,
    });
  }
  if (stock.kind === "off") warnings.push({ kind: "spoolman_off" });
  else if (stock.kind === "unknown") warnings.push({ kind: "stock_unknown", reason: stock.reason });
  else if (needed !== null && stock.grams < needed) {
    warnings.push({ kind: "stock_short", available: stock.grams, needed });
  }
  return {
    required,
    match,
    warnings,
    runOut: runOutOf(required, match, stock),
    stockActions: stock.kind === "stock",
  };
}

const slotText = (s: LoadedSlot) => `${spoolName(s)} ${s.label.trim() || "(no label)"}`;

const LOADED_UNKNOWN: Record<LoadedUnknownReason, string> = {
  no_printer: "Loaded filament: Unknown. No printer is known for this.",
  no_slots: "Loaded filament: Unknown. The printer reports no filament slots.",
  slot_unreported: "Loaded filament: Unknown. A slot reports no filament.",
};

export function warningText(warning: FilamentWarning): string {
  switch (warning.kind) {
    case "wrong_loaded": {
      const needs = warning.required.label.trim() || warning.required.filamentId;
      const what = warning.differs === "filament" ? "material or color" : warning.differs;
      return `Wrong ${what} loaded: needs ${needs}; loaded ${warning.loaded.map(slotText).join(", ")}.`;
    }
    case "loaded_unknown":
      return LOADED_UNKNOWN[warning.reason];
    case "spool_light":
      return `Spool too light: ${warning.spool} has ${warning.remaining} g; this needs ${warning.needed} g.`;
    case "stock_short":
      return `Short in Spoolman: ${warning.available} g on hand; this needs ${warning.needed} g.`;
    case "spoolman_off":
      return "Spoolman off: stock is not checked.";
    case "stock_unknown":
      return `Stock: Unknown. ${warning.reason}.`;
  }
}

export function runOutText(runOut: RunOut): string {
  switch (runOut.kind) {
    case "runs_out":
      return `${runOut.spool} runs out at ${runOut.percent}%`;
    case "enough":
      return `${runOut.spool} has enough`;
    case "unknown":
      return "Unknown";
  }
}

const UNKNOWN_STOCK: Record<
  Extract<FilamentNeed["grams_available"], { kind: "unknown" }>["reason"],
  string
> = {
  not_spoolman: "This filament is not from Spoolman",
  integration_missing: "The Spoolman integration it names is not set up",
  integration_disabled: "Its Spoolman integration is turned off",
  unreachable: "Spoolman could not be reached",
  filament_missing: "Spoolman has no filament with this ID",
  spool_weight_missing: "A spool of it reports no remaining weight",
};

/** Spoolman stock from a shortfall row; `off` when the read says the Module is off. */
export function stockFromNeed(need: FilamentNeed | null, moduleOff: boolean): SpoolmanStock {
  if (moduleOff) return { kind: "off" };
  if (!need) return { kind: "unknown", reason: "Spoolman has no row for this filament" };
  const available = need.grams_available;
  if (available.kind === "unknown")
    return { kind: "unknown", reason: UNKNOWN_STOCK[available.reason] };
  return { kind: "stock", grams: available.grams, spoolCount: available.spool_ids.length };
}

/** The grams a shortfall row says are needed, or null when no print recorded them. */
export const gramsOf = (needed: FilamentNeed["grams_needed"]) =>
  needed.kind === "unknown" ? null : needed.grams;

export const requiredFromNeed = (
  need: FilamentNeed,
  gramsNeeded = gramsOf(need.grams_needed),
): RequiredFilament => ({
  filamentId: need.filament_color_id,
  label: need.label,
  material: need.material ?? null,
  color: need.color_hex ?? null,
  gramsNeeded,
});
