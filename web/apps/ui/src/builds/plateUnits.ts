import { CoreError } from "../core/client";
import { reason } from "../core/writes";
import { plural } from "../screen/plate";
import { FILE_REASONS } from "./exportDownload";
import type { PlatePrinter, SetupPlateWorkspace, SetupUnit } from "./managedPlates";

/** One Part of the accepted Plan with its units still to print. */
export interface PartUnits {
  id: number;
  filename: string;
  /** Where the Part comes from, which tells two Parts with one file name apart. */
  detail: string;
  /** How many units the Plan calls for, printed ones included. */
  required: number;
  /** The units still to print, by the number Checkoff shows. */
  units: { token: string; number: number }[];
}

/** The Parts with units still to print, in Plan order. Printed units are not laid out again. */
export function partsToPrint(units: readonly SetupUnit[]): PartUnits[] {
  const parts = new Map<number, PartUnits>();
  for (const unit of units) {
    const part = parts.get(unit.part_id) ?? {
      id: unit.part_id,
      filename: unit.filename,
      detail: [unit.source_layer, unit.source_directory, unit.role].filter(Boolean).join(" · "),
      required: 0,
      units: [],
    };
    parts.set(unit.part_id, part);
    // The core lists a Part's units in order, so its place is the unit's number.
    part.required += 1;
    if (!unit.completed) part.units.push({ token: unit.token, number: part.required });
  }
  return [...parts.values()].filter((part) => part.units.length > 0);
}

/** "unit 4", or "units 1 to 3 and 5". */
export function unitNumbers(numbers: readonly number[]): string {
  const runs: [number, number][] = [];
  for (const n of numbers) {
    const last = runs.at(-1);
    if (last && last[1] === n - 1) last[1] = n;
    else runs.push([n, n]);
  }
  const texts = runs.flatMap(([from, to]) =>
    to - from > 1 ? [`${from} to ${to}`] : from === to ? [`${from}`] : [`${from}`, `${to}`],
  );
  const list =
    texts.length > 1 ? `${texts.slice(0, -1).join(", ")} and ${texts.at(-1)}` : texts.join("");
  return `${numbers.length === 1 ? "unit" : "units"} ${list}`;
}

export const countUnits = (parts: readonly PartUnits[]) =>
  parts.reduce((sum, part) => sum + part.units.length, 0);

/** The Parts with only the units `keep` accepts, without the Parts that have none left. */
export const pickUnits = (parts: readonly PartUnits[], keep: (token: string) => boolean) =>
  parts
    .map((part) => ({ ...part, units: part.units.filter(({ token }) => keep(token)) }))
    .filter((part) => part.units.length > 0);

/** The same text for two reads that leave the user the same choice to make. */
export const choiceKey = ({
  basis,
  expected_plate_revision_id,
  printers,
  units,
}: SetupPlateWorkspace) =>
  JSON.stringify([
    basis,
    expected_plate_revision_id,
    printers,
    units.map(({ token, completed }) => [token, completed]),
  ]);

/** What a newer read changed about the choice on screen, in words. */
export function changeText(before: SetupPlateWorkspace, after: SetupPlateWorkspace): string {
  const left = (workspace: SetupPlateWorkspace) =>
    new Set(workspace.units.filter((unit) => !unit.completed).map((unit) => unit.token));
  const [old, now] = [left(before), left(after)];
  const added = [...now].filter((token) => !old.has(token)).length;
  const gone = [...old].filter((token) => !now.has(token)).length;
  const changes = [
    added > 0 && `${plural(added, "unit")} to print ${added === 1 ? "was" : "were"} added.`,
    gone > 0 && `${plural(gone, "unit")} ${gone === 1 ? "is" : "are"} no longer to print.`,
    JSON.stringify(before.printers) !== JSON.stringify(after.printers) &&
      "The printers you can choose changed.",
  ].filter((text) => text !== false);
  const what =
    JSON.stringify(before.basis) === JSON.stringify(after.basis)
      ? "This Build changed while you were choosing."
      : "The accepted Plan changed while you were choosing.";
  return [
    what,
    ...(changes.length > 0 ? changes : ["The units to print are the same."]),
    "Check the printers below before you go on.",
  ].join(" ");
}

/** Refusals that mean the Plan or its Plates are no longer the ones on screen. */
const STALE = new Set(["accepted_plan_changed", "plate_revision_changed"]);

/** What the core says is wrong with one unit, in words. */
function unitProblem(error: CoreError, printers: readonly PlatePrinter[]): string {
  const code = error.code ?? "";
  if (code === "unit_too_large") {
    const printer = printers.find(({ id }) => id === error.unit?.printerId)?.name;
    return `does not fit ${printer ?? "that printer"}. Choose another printer for it, or leave it off.`;
  }
  if (code === "invalid_stl") return "cannot be laid out: its file is not a valid STL.";
  if (code === "degenerate_geometry") return "cannot be laid out: its model has no volume.";
  return `cannot be laid out: its file ${FILE_REASONS[code] ?? "is unavailable"}.`;
}

/** Why the core did not prepare the Plates, naming the unit it refused. */
export function refusalText(
  error: Error,
  parts: readonly PartUnits[],
  printers: readonly PlatePrinter[],
): string {
  if (!(error instanceof CoreError)) return `No Plates were prepared. ${reason(error)}`;
  if (STALE.has(error.code ?? ""))
    return "No Plates were prepared, because the accepted Plan or its Plates had changed.";
  if (error.code === "limit_exceeded")
    return "No Plates were prepared: these models are too large to lay out together. Choose fewer units.";
  for (const part of parts) {
    const unit = part.units.find(({ token }) => token === error.unit?.token);
    if (unit)
      return `No Plates were prepared. ${part.filename} unit ${unit.number} ${unitProblem(error, printers)}`;
  }
  return `No Plates were prepared. ${reason(error)}`;
}
