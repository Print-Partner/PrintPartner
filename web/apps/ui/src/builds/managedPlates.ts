import { z } from "zod";
import { CoreError, fetchCore, RedirectedRead } from "../core/client";
import { ContractError, RequestContractError } from "../core/rust";

const managedPlateUnitSchema = z.object({
  token: z.string(),
  object_name: z.string().optional(),
  filename: z.string().optional(),
  x_um: z.number().int().nonnegative().optional(),
  y_um: z.number().int().nonnegative().optional(),
  width_um: z.number().int().positive().optional(),
  depth_um: z.number().int().positive().optional(),
  height_um: z.number().int().positive().optional(),
  filament_hex: z.string().optional(),
  placement: z.string().optional(),
  pinned: z.boolean().optional(),
  completed: z.boolean().optional(),
});

const managedPlateSchema = z.object({
  plate_id: z.string().min(1),
  ordinal: z.number().int().positive(),
  printer: z.object({
    id: z.string(),
    name: z.string(),
    model: z.string(),
    bed_width_um: z.number().int().positive().optional(),
    bed_depth_um: z.number().int().positive().optional(),
    bed_height_um: z.number().int().positive().optional(),
    margin_um: z.number().int().nonnegative().optional(),
  }),
  units: z.array(managedPlateUnitSchema),
});

/** The accepted Plan a layout is for. The core refuses one made for another. */
const plateBasisSchema = z.object({
  profile_id: z.number().int().positive(),
  plan_version: z.number().int().positive(),
  plan_revision_id: z.number().int().positive(),
  plan_revision_digest: z.string(),
  required_unit_mapping_digest: z.string(),
});

const platePrinterSchema = z.object({
  id: z.string(),
  name: z.string(),
  model: z.string(),
  // Not shown, but a new size is a new choice: what fits on the printer changes with it.
  bed_width_um: z.number(),
  bed_depth_um: z.number(),
  bed_height_um: z.number(),
  margin_um: z.number(),
});

const setupUnitSchema = z.object({
  token: z.string(),
  part_id: z.number().int(),
  filename: z.string(),
  source_directory: z.string(),
  source_layer: z.string(),
  role: z.string(),
  completed: z.boolean(),
});

const plateWorkspaceSchema = z.discriminatedUnion("kind", [
  z.object({ kind: z.literal("empty_plan") }),
  z.object({
    kind: z.literal("setup"),
    basis: plateBasisSchema,
    expected_plate_revision_id: z.number().int().positive().nullable(),
    printers: z.array(platePrinterSchema),
    units: z.array(setupUnitSchema),
  }),
  z.object({
    kind: z.literal("ready"),
    plate_revision_id: z.number().int().positive(),
    plate_revision_number: z.number().int().positive(),
    plates: z.array(managedPlateSchema),
    unplaced: z.array(z.unknown()),
    unassigned: z.array(z.object({ completed: z.boolean() })),
  }),
]);

const slicerInstanceSchema = z.object({
  id: z.string().min(1),
  name: z.string().min(1),
  available: z.boolean(),
});

const slicerPickerSchema = z.object({
  instances: z.array(slicerInstanceSchema),
  default_instance_id: z.string().min(1).nullable(),
});

const slicerHandoffRequestSchema = z.strictObject({
  plate_revision_id: z.number().int().positive(),
  plate_ordinal: z.number().int().positive(),
  instance_id: z.string().min(1).nullable(),
});

const slicerDeliverySchema = z.object({
  instance_id: z.string().min(1),
  filename: z.string().min(1),
  already_delivered: z.boolean(),
});

export type ManagedPlateUnit = z.output<typeof managedPlateUnitSchema>;
export type ManagedPlate = z.output<typeof managedPlateSchema>;
export type ManagedPlateWorkspace = z.output<typeof plateWorkspaceSchema>;
export type ReadyPlateWorkspace = Extract<ManagedPlateWorkspace, { kind: "ready" }>;
export type SetupPlateWorkspace = Extract<ManagedPlateWorkspace, { kind: "setup" }>;
export type SetupUnit = z.output<typeof setupUnitSchema>;
export type PlatePrinter = z.output<typeof platePrinterSchema>;
type SlicerInstance = z.output<typeof slicerInstanceSchema>;
export type SlicerPicker = z.output<typeof slicerPickerSchema>;
export type SlicerHandoffRequest = z.input<typeof slicerHandoffRequestSchema>;
export type SlicerDelivery = z.output<typeof slicerDeliverySchema>;

const NO_RETRY_STATUSES = new Set([401, 403, 404]);

function shouldRetryCoreRead(failures: number, error: Error): boolean {
  if (error instanceof RedirectedRead) return false;
  if (error instanceof ContractError) return false;
  if (error instanceof CoreError && NO_RETRY_STATUSES.has(error.status)) return false;
  return failures < 3;
}

async function parseCoreJson<T>(
  path: string,
  response: Response,
  schema: z.ZodType<T>,
): Promise<T> {
  const parsed = schema.safeParse(await response.json().catch(() => undefined));
  if (!parsed.success) throw new ContractError(path);
  return parsed.data;
}

async function readCheckedJson<T>(
  path: string,
  schema: z.ZodType<T>,
  signal?: AbortSignal,
): Promise<T> {
  const response = await fetchCore(
    path,
    { headers: { accept: "application/json" }, signal },
    { rejectRedirect: true },
  );
  return parseCoreJson(path, response, schema);
}

export const managedPlatesQuery = (build: number) => ({
  queryKey: ["core", "plates", build] as const,
  queryFn: ({ signal }: { signal: AbortSignal }) =>
    readCheckedJson(`/api/v2/plans/${build}/plates`, plateWorkspaceSchema, signal),
  retry: shouldRetryCoreRead,
});

/** Prepare Plates stopped before its write, so the core has not changed anything. */
export class NothingSent extends Error {}

/** Reads the Plates once more, and throws `NothingSent` unless the choice on screen still stands. */
export async function checkChoice(build: number, shown: SetupPlateWorkspace): Promise<void> {
  let now: ManagedPlateWorkspace;
  try {
    now = await readCheckedJson(`/api/v2/plans/${build}/plates`, plateWorkspaceSchema);
  } catch {
    throw new NothingSent(
      "No Plates were prepared, because Print Partner could not check whether this Build had changed. Nothing was sent to the core.",
    );
  }
  if (now.kind !== "setup" || choiceKey(now) !== choiceKey(shown))
    throw new NothingSent(
      "No Plates were prepared, because something had changed since this choice was shown.",
    );
}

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

/**
 * Lays the named units out on new Plates for the accepted Plan that `workspace` shows. The core
 * refuses it when the Plan or its Plates have changed since, and answers a repeat with the
 * Plates it made the first time. It does not see that a unit was printed or that a printer was
 * changed, so `checkChoice` comes first. It sends nothing to a printer.
 */
export async function preparePlates(
  build: number,
  workspace: SetupPlateWorkspace,
  printerOf: ReadonlyMap<string, string>,
): Promise<ManagedPlateWorkspace> {
  const path = `/api/v2/plans/${build}/plates/initialize`;
  const response = await fetchCore(path, {
    method: "POST",
    headers: { accept: "application/json", "content-type": "application/json" },
    body: JSON.stringify({
      expected: workspace.basis,
      expected_plate_revision_id: workspace.expected_plate_revision_id,
      assignments: [...printerOf].map(([token, printer]) => ({ token, printer_id: printer })),
    }),
  });
  return parseCoreJson(path, response, plateWorkspaceSchema);
}

export const slicerPickerQuery = () => ({
  queryKey: ["core", "slicer-instances"] as const,
  queryFn: ({ signal }: { signal: AbortSignal }) =>
    readCheckedJson("/api/v2/slicer-instances", slicerPickerSchema, signal),
  retry: shouldRetryCoreRead,
});

export function managedArchivePath(build: number, plateRevisionId: number): string {
  return `/api/v2/plans/${build}/exports/managed-3mf?plate_revision_id=${plateRevisionId}`;
}

export async function deliverPlateToSlicer(
  build: number,
  input: SlicerHandoffRequest,
): Promise<SlicerDelivery> {
  const path = `/api/v2/plans/${build}/exports/slicer-handoff`;
  const body = slicerHandoffRequestSchema.safeParse(input);
  if (!body.success) throw new RequestContractError(path);
  const response = await fetchCore(path, {
    method: "POST",
    headers: { accept: "application/json", "content-type": "application/json" },
    body: JSON.stringify(body.data),
  });
  return parseCoreJson(path, response, slicerDeliverySchema);
}

export type DefaultPickerStatus =
  | { kind: "active"; instance: SlicerInstance }
  | { kind: "missing" }
  | { kind: "unavailable" }
  | { kind: "selection-unavailable" };

export type PickerSelection =
  | { kind: "empty" }
  | { kind: "none-available"; instances: readonly SlicerInstance[] }
  | {
      kind: "ready";
      instances: readonly SlicerInstance[];
      selected: SlicerInstance | null;
      defaultStatus: DefaultPickerStatus;
    };

/**
 * Resolves the picker selection without silently switching to another instance when
 * the configured default or the user's earlier choice is missing or unavailable.
 */
export function resolvePickerSelection(
  picker: SlicerPicker,
  chosenId: string | undefined,
): PickerSelection {
  if (picker.instances.length === 0) return { kind: "empty" };
  const available = picker.instances.filter((instance) => instance.available);
  if (available.length === 0) {
    return { kind: "none-available", instances: picker.instances };
  }

  const defaultInstance =
    picker.default_instance_id === null
      ? null
      : (available.find((instance) => instance.id === picker.default_instance_id) ?? null);
  const baseDefaultStatus: DefaultPickerStatus = defaultInstance
    ? { kind: "active", instance: defaultInstance }
    : picker.instances.some((instance) => !instance.available)
      ? { kind: "unavailable" }
      : { kind: "missing" };

  let selected: SlicerInstance | null;
  let defaultStatus: DefaultPickerStatus = baseDefaultStatus;
  if (chosenId === undefined) {
    selected = defaultInstance;
  } else if (chosenId === "") {
    selected = null;
  } else {
    selected = available.find((instance) => instance.id === chosenId) ?? null;
    if (!selected) defaultStatus = { kind: "selection-unavailable" };
  }

  return {
    kind: "ready",
    instances: picker.instances,
    selected,
    defaultStatus,
  };
}
