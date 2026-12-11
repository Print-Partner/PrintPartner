import type { FarmPrinterList, FleetSpoolList } from "@print-partner/rust-client";
import { queryOptions, useQuery } from "@tanstack/react-query";
import { useCallback } from "react";
import { filled } from "./filament";
import { useModule } from "./modules";
import { readCore } from "./rust";

export type FleetSpool = Extract<FleetSpoolList, { kind: "ready" }>["spools"][number];
type LoadedFilament = FarmPrinterList["printers"][number]["loaded_filaments"][number];

/**
 * `GET /api/v2/spools`: every Spoolman spool and the printer slots that name it. The core
 * reads Spoolman for it, so it is read on its own and never holds up the printers read.
 */
export const spoolsQuery = queryOptions({
  queryKey: ["core", "spools"],
  queryFn: ({ signal }) => readCore("listSpools", {}, signal),
  staleTime: 30_000,
  retry: 1,
});

/**
 * One slot with its stored spool's Spoolman facts filled in. A fact Spoolman lacks, blank
 * included, keeps the slot's own; a blank slot fact never blocks Spoolman's.
 */
function joinSlot(slot: LoadedFilament, spool: FleetSpool | undefined): LoadedFilament {
  if (!spool) return slot;
  return {
    ...slot,
    filament_color_id: filled(slot.filament_color_id) ?? filled(spool.filament_id),
    material: filled(spool.material) ?? filled(slot.material),
    color_hex: filled(slot.color_hex) ?? filled(spool.color_hex),
    spool_name: filled(spool.name) ?? filled(slot.spool_name),
    remaining_grams: spool.remaining_grams ?? slot.remaining_grams,
  };
}

/**
 * The printers read with each slot's stored `spool_id` joined to its Fleet Spools row, so
 * Tonight and a Build's filament checks see the spool's material, name and grams left. Pure.
 * A spools read that is missing, `module_off`, or that lists no such spool (its integration is
 * disabled or unreachable) changes nothing: those facts stay unknown, never guessed.
 */
export function joinSpools(
  list: FarmPrinterList,
  spools: FleetSpoolList | undefined,
): FarmPrinterList {
  if (spools?.kind !== "ready" || spools.spools.length === 0) return list;
  const byId = new Map(spools.spools.map((s) => [s.spool_id, s]));
  return {
    ...list,
    printers: list.printers.map((p) => ({
      ...p,
      loaded_filaments: p.loaded_filaments.map((slot) =>
        joinSlot(slot, byId.get(filled(slot.spool_id) ?? "")),
      ),
    })),
  };
}

/**
 * A `select` for a printers query that joins the Fleet Spools read once it answers. Until then,
 * and when it fails or the Spoolman Module is off, the printers pass through unchanged.
 */
export function useSpoolJoin(enabled: boolean) {
  const spoolmanOff = useModule("spoolman")?.state === "off";
  const spools = useQuery({ ...spoolsQuery, enabled: enabled && !spoolmanOff }).data;
  return useCallback((list: FarmPrinterList) => joinSpools(list, spools), [spools]);
}
