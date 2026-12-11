import type { FleetSpoolList } from "@print-partner/rust-client";
import type { FleetSpool } from "./spools";

// Test-only: Fleet Spools rows as `GET /api/v2/spools` answers them.

export const SPOOL_ID = "spoolman:local:spool:11";

export const fleetSpool = (extra: Partial<FleetSpool> = {}): FleetSpool => ({
  spool_id: SPOOL_ID,
  integration_id: "local",
  filament_id: "spoolman:local:filament:2",
  name: "S-11",
  vendor: "Prusament",
  material: "PLA",
  color_hex: "#1a1a1a",
  remaining_grams: 620,
  initial_grams: 1000,
  location: "Shelf A",
  lot_nr: "LOT-7",
  comment: null,
  last_used: null,
  loaded_on: [],
  ...extra,
});

export const spoolsReady = (
  spools: FleetSpool[],
  integrations: Extract<FleetSpoolList, { kind: "ready" }>["integrations"] = [
    { id: "local", status: "read" },
  ],
): FleetSpoolList => ({ kind: "ready", integrations, spools });

export const SPOOLS_OFF: FleetSpoolList = {
  kind: "module_off",
  module: "spoolman",
  reason: "turned_off",
};
