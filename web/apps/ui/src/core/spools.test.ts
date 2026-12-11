import type { FarmPrinterList } from "@print-partner/rust-client";
import { describe, expect, it } from "vitest";
import { joinSpools } from "./spools";
import { fleetSpool, SPOOL_ID, SPOOLS_OFF, spoolsReady } from "./spools.test-utils";

type Slot = FarmPrinterList["printers"][number]["loaded_filaments"][number];

const farm = (slots: Slot[]): FarmPrinterList => ({
  printers: [
    {
      id: "p1",
      name: "Micron",
      model: "Micron",
      integration: null,
      state: { execution: "idle", bed_clear: "clear", display: "ready" },
      reason: null,
      last_heard_at: null,
      progress_percent: null,
      loaded_filaments: slots,
    },
  ],
});

const slotsOf = (list: FarmPrinterList) => list.printers[0]!.loaded_filaments;
const STORED: Slot = { slot: 1, filament_color_id: null, label: "", spool_id: SPOOL_ID };

describe("joinSpools (GRE-2232)", () => {
  it("fills material, color, spool name and grams from the slot's Spoolman spool", () => {
    const joined = joinSpools(farm([STORED]), spoolsReady([fleetSpool()]));
    expect(slotsOf(joined)).toEqual([
      {
        slot: 1,
        filament_color_id: "spoolman:local:filament:2",
        label: "",
        spool_id: SPOOL_ID,
        material: "PLA",
        color_hex: "#1a1a1a",
        spool_name: "S-11",
        remaining_grams: 620,
      },
    ]);
  });

  it("keeps the slot's own filament and color and never overwrites them with a guess", () => {
    const slot: Slot = {
      ...STORED,
      filament_color_id: "f-own",
      label: "Own",
      color_hex: "#ff0000",
    };
    const spool = fleetSpool({
      material: null,
      name: null,
      remaining_grams: null,
      color_hex: "#00ff00",
    });
    expect(slotsOf(joinSpools(farm([slot]), spoolsReady([spool])))).toEqual([
      { ...slot, material: null, spool_name: null, remaining_grams: undefined },
    ]);
  });

  it("treats blank text as missing on both sides and trims the stored spool_id", () => {
    const slot: Slot = {
      ...STORED,
      spool_id: ` ${SPOOL_ID} `,
      filament_color_id: " ",
      color_hex: "",
    };
    const joined = slotsOf(
      joinSpools(farm([slot]), spoolsReady([fleetSpool({ material: " " })])),
    )[0];
    expect(joined).toMatchObject({
      filament_color_id: "spoolman:local:filament:2",
      color_hex: "#1a1a1a",
      material: null,
      spool_name: "S-11",
    });
  });

  it("changes nothing when the read is module_off, missing, or does not list the spool", () => {
    const list = farm([STORED, { slot: 2, filament_color_id: "f", label: "No spool" }]);
    expect(joinSpools(list, SPOOLS_OFF)).toBe(list);
    expect(joinSpools(list, undefined)).toBe(list);
    const unreachable = spoolsReady([], [{ id: "local", status: "unreachable" }]);
    expect(joinSpools(list, unreachable)).toBe(list);
    const other = joinSpools(
      list,
      spoolsReady([fleetSpool({ spool_id: "spoolman:local:spool:99" })]),
    );
    expect(slotsOf(other)).toEqual(slotsOf(list));
  });
});
