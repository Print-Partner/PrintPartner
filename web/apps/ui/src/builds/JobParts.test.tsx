import type {
  CheckoffResultList,
  FilamentShortfalls,
  FleetSpoolList,
  Health,
  ProfileSummary,
} from "@print-partner/rust-client";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import axe from "axe-core";
import { createMemoryRouter } from "react-router";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App, createQueryClient } from "../App";
import { routes } from "../routes";
import { slotFromCore, type LoadedSlot } from "../core/filament";
import { fleetSpool, SPOOL_ID, spoolsReady } from "../core/spools.test-utils";
import {
  checkFilament,
  requiredFromNeed,
  runOutText,
  warningText,
  type RequiredFilament,
} from "./filamentWarnings";
import { printer, READY, type Printer } from "./sendQueueFake.test-utils";
import { INITIAL_ROWS, VirtualizedPartsList } from "../screen/VirtualizedPartsList";

type Job = CheckoffResultList["results"][number];
type Need = Extract<FilamentShortfalls, { kind: "ready" }>["filaments"][number];

const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });

const health = (modules: Health["modules"]): Health => ({
  ok: true,
  authenticated: true,
  authentication_required: true,
  capabilities: [],
  degraded_detail: null,
  discord_oauth_configured: false,
  github_oauth_configured: false,
  multi_user: false,
  owner_mapping_required: false,
  registration_open: false,
  single_user_auth: true,
  single_user_setup_required: false,
  modules,
});
const FARM_ON: NonNullable<Health["modules"]> = [{ module: "farm", state: "on" }];

const FILAMENT_ID = "spoolman:local:filament:2";
const LABEL = "Prusament PLA · Galaxy Black";

const job = (id: string, parts: [number, string][], extra: Partial<Job> = {}): Job => ({
  id,
  profile_id: 2,
  printer_id: "p1",
  integration_id: "p1-host",
  filename: `${id}.gcode`,
  state: "watching",
  host_outcome: null,
  created_at: "2026-12-01T18:00:00.000Z",
  completed_at: null,
  applied_at: null,
  unit_count: parts.length,
  units: parts.map(([partId, filename], i) => ({
    part_id: partId,
    unit_index: i,
    part_filename: filename,
  })),
  resolved_unit_count: 0,
  resolved_units: [],
  ...extra,
});

const need = (extra: Partial<Need> = {}): Need => ({
  filament_color_id: FILAMENT_ID,
  label: LABEL,
  grams_needed: { kind: "measured", grams: 42, job_count: 1 },
  grams_available: { kind: "spoolman", grams: 752, spool_ids: [7] },
  status: { kind: "sufficient" },
  parts: [
    {
      part_id: 11,
      filename: "bracket.stl",
      remaining_units: 1,
      grams_needed: { kind: "measured", grams: 42, job_count: 1 },
    },
  ],
  ...extra,
});

const ready = (filaments: Need[]): FilamentShortfalls => ({
  kind: "ready",
  profile_id: 2,
  revision_id: 1,
  plan_version: 1,
  filaments,
});

const FAILED = job(
  "failed-plate",
  [
    [11, "bracket.stl"],
    [12, "gear.stl"],
    [13, "lid.stl"],
  ],
  { state: "host_failed", host_outcome: "failed", completed_at: "2026-12-01T19:00:00.000Z" },
);

function core({
  jobs = [FAILED],
  printers = [printer("p1", "Micron", READY)],
  shortfalls = ready([need()]),
  spools = null,
}: {
  jobs?: Job[];
  printers?: Printer[];
  shortfalls?: FilamentShortfalls;
  spools?: FleetSpoolList | null;
} = {}) {
  return vi.fn(async (path: string, init?: RequestInit) => {
    if (init?.method && init.method !== "GET") throw new Error(`unexpected write ${path}`);
    if (path === "/health") return json(health(FARM_ON));
    if (path === "/api/v2/printers") return json({ printers });
    if (path === "/api/v2/printer-send-queue") return json({ items: [] });
    if (path === "/api/v2/printer-checkoff") return json({ results: jobs });
    if (path === "/api/v2/plans/2/filament-shortfalls") return json(shortfalls);
    if (path === "/api/v2/spools" && spools) return json(spools);
    return json(
      { type: "urn:print-partner:problem:not-found", title: "Not Found", status: 404 },
      404,
    );
  });
}

function renderProduction(fetchMock: ReturnType<typeof core>) {
  vi.stubGlobal("fetch", fetchMock);
  const router = createMemoryRouter(routes, { initialEntries: ["/builds/2/production"] });
  const queryClient = createQueryClient();
  queryClient.setDefaultOptions({
    queries: { ...queryClient.getDefaultOptions().queries, retry: false },
  });
  render(<App router={router} queryClient={queryClient} />);
}

const panel = () => screen.findByRole("region", { name: "Job & Parts" });
const wcag = (el: Element) =>
  axe.run(el, {
    runOnly: {
      type: "tag",
      values: ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22a", "wcag22aa"],
    },
    rules: { "color-contrast": { enabled: false } },
  });
/** The text of the `dd` after a `dt` named `term` inside `el`. */
const factIn = (el: HTMLElement) => (term: string) =>
  within(el).getByText(term, { selector: "dt" }).nextElementSibling?.textContent;
const card = (name: string) => screen.findByRole("article", { name });
const rowsOf = (list: HTMLElement) =>
  Array.from(list.children).filter((c) => !(c as HTMLElement).hasAttribute("data-spacer"));

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("GRE-2213 Job & Parts on the Production tab", () => {
  it("shows the failed plate's Parts inline, with no expand control", async () => {
    renderProduction(core());
    const failed = await card("Failed plate: failed-plate.gcode");
    const list = within(failed).getByRole("list", { name: "Parts on failed-plate.gcode" });
    expect(
      within(list)
        .getAllByRole("listitem")
        .map((li) => li.textContent),
    ).toEqual(["bracket.stl1 unit", "gear.stl1 unit", "lid.stl1 unit"]);
    expect(failed.textContent).toContain("Failed on the printer");
    expect(failed.textContent).toContain("Micron");
    expect(failed.querySelector("details")).toBeNull();
    expect(within(failed).queryByRole("button", { name: /show|expand/i })).toBeNull();
  });

  it("warns when the loaded filament is a different material or color", async () => {
    renderProduction(
      core({
        printers: [
          {
            ...printer("p1", "Micron", READY),
            loaded_filaments: [
              { slot: 0, filament_color_id: "spoolman:local:filament:9", label: "PLA Red" },
            ],
          },
        ],
      }),
    );
    const failed = await card("Failed plate: failed-plate.gcode");
    await waitFor(() =>
      expect(within(failed).getByRole("list", { name: "Filament warnings" }).textContent).toContain(
        `Wrong material or color loaded: needs ${LABEL}; loaded Slot 0 PLA Red.`,
      ),
    );
  });

  it("says Spoolman is short and the loaded run-out is Unknown when the printer reports no grams", async () => {
    renderProduction(
      core({
        printers: [
          {
            ...printer("p1", "Micron", READY),
            loaded_filaments: [{ slot: 1, filament_color_id: FILAMENT_ID, label: LABEL }],
          },
        ],
        shortfalls: ready([
          need({
            grams_available: { kind: "spoolman", grams: 10, spool_ids: [7] },
            status: { kind: "short", short_grams: 32 },
          }),
        ]),
      }),
    );
    const failed = await card("Failed plate: failed-plate.gcode");
    await waitFor(() =>
      expect(failed.textContent).toContain("Short in Spoolman: 10 g on hand; this needs 42 g."),
    );
    const runOut = within(failed).getByText("Loaded spool run-out", { selector: "dt" });
    expect(runOut.nextElementSibling?.textContent).toBe("Unknown");
    expect(failed.textContent).not.toMatch(/runs out at \d+%/);
    expect(within(failed).getByRole("button", { name: "Refresh stock" })).toBeTruthy();
  });

  it("reads the loaded spool's grams and filament from the Fleet Spools join (GRE-2232)", async () => {
    const withSlot = (slot: Partial<Printer["loaded_filaments"][number]>) => [
      {
        ...printer("p1", "Micron", READY),
        loaded_filaments: [
          { slot: 1, filament_color_id: null, label: "", spool_id: SPOOL_ID, ...slot },
        ],
      },
    ];
    renderProduction(
      core({
        printers: withSlot({ filament_color_id: FILAMENT_ID, label: LABEL }),
        spools: spoolsReady([fleetSpool({ filament_id: FILAMENT_ID, remaining_grams: 10 })]),
      }),
    );
    const failed = await card("Failed plate: failed-plate.gcode");
    await waitFor(() => expect(failed.textContent).toMatch(/S-11 runs out at \d+%/));
    cleanup();
    renderProduction(
      core({
        printers: withSlot({}),
        spools: spoolsReady([
          fleetSpool({ filament_id: "spoolman:local:filament:9", material: "PETG" }),
        ]),
      }),
    );
    const wrong = await card("Failed plate: failed-plate.gcode");
    await waitFor(() =>
      expect(within(wrong).getByRole("list", { name: "Filament warnings" }).textContent).toContain(
        "loaded S-11",
      ),
    );
  });

  it("with Spoolman off says so and offers no stock action", async () => {
    renderProduction(
      core({ shortfalls: { kind: "module_off", module: "spoolman", reason: "default_off" } }),
    );
    const failed = await card("Failed plate: failed-plate.gcode");
    await waitFor(() =>
      expect(
        within(failed).getByText("Loaded spool run-out", { selector: "dt" }).nextElementSibling
          ?.textContent,
      ).toBe("Spoolman off"),
    );
    expect(failed.textContent).toContain("Spoolman off: stock and run-out are not checked.");
    expect(within(failed).queryByRole("button", { name: "Refresh stock" })).toBeNull();
    expect(failed.textContent).not.toMatch(/\d+ g on hand/);
  });

  it("renders a 320-line plate one row per line against the page scroll, with no inner scroll box", async () => {
    const parts: [number, string][] = Array.from({ length: 320 }, (_, i) => [
      1000 + i,
      `part-${String(i).padStart(3, "0")}.stl`,
    ]);
    renderProduction(core({ jobs: [job("big-plate", parts, { state: "host_failed" })] }));
    const big = await card("Failed plate: big-plate.gcode");
    const list = within(big).getByRole("list", { name: "Parts on big-plate.gcode" });
    expect(list.hasAttribute("data-virtualized")).toBe(true);
    const first = rowsOf(list);
    expect(first.length).toBeGreaterThan(0);
    expect(first.length).toBeLessThan(320);
    expect(first[0]!.textContent).toContain("part-000.stl");
    expect(list.querySelector("[data-spacer]")).toBeTruthy();
    // No inner scroll box anywhere from the list up to the page.
    for (let el: HTMLElement | null = list; el; el = el.parentElement) {
      expect(["auto", "scroll"]).not.toContain(getComputedStyle(el).overflowY);
      expect(el.style.overflowY).toBe("");
      expect(el.style.maxHeight).toBe("");
    }

    // Scroll the page so the list's top is 8,000 px above the viewport.
    vi.spyOn(list, "getBoundingClientRect").mockReturnValue({
      top: -8000,
      bottom: -8000 + 320 * 44,
      left: 0,
      right: 800,
      width: 800,
      height: 320 * 44,
      x: 0,
      y: -8000,
      toJSON: () => ({}),
    });
    await act(async () => {
      fireEvent.scroll(document);
      await new Promise((r) => requestAnimationFrame(() => r(null)));
    });
    await waitFor(() => expect(list.textContent).toContain("part-181.stl"));
    expect(list.textContent).not.toContain("part-000.stl");
    expect(rowsOf(list).length).toBeLessThan(320);
  });

  it("has no axe violations", async () => {
    renderProduction(
      core({
        printers: [
          {
            ...printer("p1", "Micron", READY),
            loaded_filaments: [
              { slot: 0, filament_color_id: "spoolman:local:filament:9", label: "PLA Red" },
            ],
          },
        ],
        jobs: [FAILED, job("running-plate", [[11, "bracket.stl"]])],
      }),
    );
    const region = await panel();
    await waitFor(() =>
      expect(within(region).getAllByRole("list", { name: "Filament warnings" })).toHaveLength(2),
    );
    const results = await wcag(region);
    expect(results.violations).toEqual([]);
  });
});

const REQUIRED: RequiredFilament = {
  filamentId: FILAMENT_ID,
  label: LABEL,
  material: "PLA",
  color: "Black",
  gramsNeeded: 100,
};
const slot = (extra: Partial<LoadedSlot> = {}): LoadedSlot => ({
  slot: 0,
  filamentId: FILAMENT_ID,
  label: LABEL,
  material: "PLA",
  color: "Black",
  spoolName: "S-11",
  remainingGrams: null,
  ...extra,
});
const STOCK = { kind: "stock", grams: 500, spoolCount: 1 } as const;

describe("filament warnings", () => {
  it("names the run-out point and a light spool when both grams are known", () => {
    const check = checkFilament(REQUIRED, [slot({ remainingGrams: 71 })], STOCK);
    expect(runOutText(check.runOut)).toBe("S-11 runs out at 71%");
    expect(check.warnings.map(warningText)).toEqual([
      "Spool too light: S-11 has 71 g; this needs 100 g.",
    ]);
  });

  it("says Unknown, never a number, when the loaded spool's grams or the need are missing", () => {
    expect(runOutText(checkFilament(REQUIRED, [slot()], STOCK).runOut)).toBe("Unknown");
    expect(
      runOutText(
        checkFilament({ ...REQUIRED, gramsNeeded: null }, [slot({ remainingGrams: 71 })], STOCK)
          .runOut,
      ),
    ).toBe("Unknown");
    expect(
      runOutText(checkFilament(REQUIRED, [slot({ remainingGrams: 71 })], { kind: "off" }).runOut),
    ).toBe("Unknown");
  });

  it("tells a wrong material from a wrong color when the core records them", () => {
    const material = checkFilament(REQUIRED, [slot({ filamentId: "x", material: "PETG" })], STOCK);
    expect(warningText(material.warnings[0]!)).toMatch(/^Wrong material loaded/);
    const color = checkFilament(REQUIRED, [slot({ filamentId: "x", color: "Red" })], STOCK);
    expect(warningText(color.warnings[0]!)).toMatch(/^Wrong color loaded/);
  });

  it("never calls a slot wrong when the printer does not report its filament", () => {
    const check = checkFilament(
      REQUIRED,
      [slot({ filamentId: "x" }), slot({ slot: 1, filamentId: null })],
      STOCK,
    );
    expect(check.warnings.map((w) => w.kind)).toEqual(["loaded_unknown"]);
    expect(checkFilament(REQUIRED, null, STOCK).warnings.map(warningText)).toEqual([
      "Loaded filament: Unknown. No printer is known for this.",
    ]);
  });

  it("Spoolman off and unreachable show as such and drop stock actions", () => {
    const off = checkFilament(REQUIRED, [slot()], { kind: "off" });
    expect(off.warnings.map(warningText)).toEqual(["Spoolman off: stock is not checked."]);
    expect(off.stockActions).toBe(false);
    const down = checkFilament(REQUIRED, [slot()], {
      kind: "unknown",
      reason: "Spoolman could not be reached",
    });
    expect(down.warnings.map(warningText)).toEqual([
      "Stock: Unknown. Spoolman could not be reached.",
    ]);
    expect(down.stockActions).toBe(false);
    expect(checkFilament(REQUIRED, [slot()], STOCK).stockActions).toBe(true);
  });
});

describe("BE-2 enriched reads in filament warnings", () => {
  it("maps the core's slot facts and keeps omitted or null ones null", () => {
    expect(
      slotFromCore({
        slot: 1,
        filament_color_id: FILAMENT_ID,
        label: LABEL,
        material: "PLA",
        color_hex: "#1a1a1a",
        spool_id: "7",
        spool_name: "S-11",
        remaining_grams: 240,
      }),
    ).toEqual({
      slot: 1,
      filamentId: FILAMENT_ID,
      label: LABEL,
      material: "PLA",
      color: "#1a1a1a",
      spoolName: "S-11",
      remainingGrams: 240,
    });
    const bare = { material: null, color: null, spoolName: null, remainingGrams: null };
    expect(slotFromCore({ slot: 0, filament_color_id: null, label: "" })).toMatchObject(bare);
    expect(
      slotFromCore({
        slot: 0,
        filament_color_id: null,
        label: "",
        material: null,
        color_hex: null,
        spool_name: null,
        remaining_grams: null,
      }),
    ).toMatchObject(bare);
  });

  it("maps a need's material and color, or null when left out", () => {
    expect(requiredFromNeed(need({ material: "PLA", color_hex: "#1A1A1A" }))).toEqual({
      filamentId: FILAMENT_ID,
      label: LABEL,
      material: "PLA",
      color: "#1A1A1A",
      gramsNeeded: 42,
    });
    expect(requiredFromNeed(need())).toMatchObject({ material: null, color: null });
  });

  it("tells material from color with the core's facts, ignoring case", () => {
    const required = requiredFromNeed(need({ material: "PLA", color_hex: "#1A1A1A" }));
    const loaded = (extra: Partial<Parameters<typeof slotFromCore>[0]>) => [
      slotFromCore({ slot: 0, filament_color_id: "other", label: "Other", ...extra }),
    ];
    const differs = (extra: Partial<Parameters<typeof slotFromCore>[0]>) =>
      checkFilament(required, loaded(extra), STOCK).warnings.find((w) => w.kind === "wrong_loaded");
    expect(differs({ material: "PETG", color_hex: "#ff0000" })).toMatchObject({
      differs: "material",
    });
    expect(differs({ material: "pla", color_hex: "#FF0000" })).toMatchObject({ differs: "color" });
    expect(differs({ material: "pla", color_hex: "#1a1a1a" })).toMatchObject({
      differs: "filament",
    });
    // One side unknown: the other side decides, or it falls back to the filament.
    expect(differs({ color_hex: "#ff0000" })).toMatchObject({ differs: "color" });
    expect(differs({})).toMatchObject({ differs: "filament" });
    expect(warningText(differs({ material: "PETG" })!)).toBe(
      `Wrong material loaded: needs ${LABEL}; loaded Slot 0 Other.`,
    );
  });

  it("runs out from the core's remaining grams, and stays Unknown when they are left out", () => {
    const required = requiredFromNeed(need());
    const known = slotFromCore({
      slot: 0,
      filament_color_id: FILAMENT_ID,
      label: LABEL,
      spool_name: "S-11",
      remaining_grams: 21,
    });
    const check = checkFilament(required, [known], STOCK);
    expect(runOutText(check.runOut)).toBe("S-11 runs out at 50%");
    expect(check.warnings.map(warningText)).toEqual([
      "Spool too light: S-11 has 21 g; this needs 42 g.",
    ]);
    const enough = slotFromCore({
      slot: 0,
      filament_color_id: FILAMENT_ID,
      label: LABEL,
      remaining_grams: 42,
    });
    expect(runOutText(checkFilament(required, [enough], STOCK).runOut)).toBe("Slot 0 has enough");
    const unknown = slotFromCore({ slot: 0, filament_color_id: FILAMENT_ID, label: LABEL });
    expect(checkFilament(required, [unknown], STOCK).runOut).toEqual({
      kind: "unknown",
      reason: "the printer does not report the loaded spool's grams",
    });
  });
});

describe("Filament facts from review round 1", () => {
  const core1 = (extra: Partial<Parameters<typeof slotFromCore>[0]>) =>
    slotFromCore({ slot: 0, filament_color_id: FILAMENT_ID, label: LABEL, ...extra });

  it("maps blank or whitespace material, color and spool name to null", () => {
    expect(core1({ material: " ", color_hex: "", spool_name: "\t" })).toMatchObject({
      material: null,
      color: null,
      spoolName: null,
    });
    expect(core1({ material: " PLA ", spool_name: " S-11 " })).toMatchObject({
      material: "PLA",
      spoolName: "S-11",
    });
    expect(requiredFromNeed(need({ material: "  ", color_hex: " " }))).toMatchObject({
      material: null,
      color: null,
    });
  });

  it("never calls a wrong material from a blank one", () => {
    const required = requiredFromNeed(need({ material: "PLA" }));
    const other = slotFromCore({ slot: 0, filament_color_id: "x", label: "X", material: " " });
    expect(checkFilament(required, [other], STOCK).warnings[0]).toMatchObject({
      differs: "filament",
    });
  });

  it("judges a duplicate filament by its fullest slot, and stays Unknown beside an unweighed one", () => {
    const required = requiredFromNeed(need());
    const light = core1({ spool_name: "S-1", remaining_grams: 10 });
    const full = core1({ slot: 1, spool_name: "S-2", remaining_grams: 300 });
    const unweighed = core1({ slot: 2, spool_name: "S-3" });
    const both = checkFilament(required, [light, full], STOCK);
    expect(runOutText(both.runOut)).toBe("S-2 has enough");
    expect(both.warnings).toEqual([]);
    const unknown = checkFilament(required, [light, unweighed], STOCK);
    expect(runOutText(unknown.runOut)).toBe("Unknown");
    expect(unknown.warnings.map((w) => w.kind)).not.toContain("spool_light");
    const lightest = checkFilament(
      required,
      [light, core1({ slot: 1, remaining_grams: 20 })],
      STOCK,
    );
    expect(runOutText(lightest.runOut)).toBe("Slot 1 runs out at 47%");
  });
});

describe("BE-2 enriched reads on Job & Parts", () => {
  const RUNNING = job("running-plate", [[11, "bracket.stl"]], {
    grams: 30,
    grams_basis: "estimated",
    filament_color_id: FILAMENT_ID,
    filament_label: LABEL,
    material: "PLA",
    color_hex: "#1a1a1a",
  });
  const loadedWith = (extra: Partial<Printer["loaded_filaments"][number]>) => [
    {
      ...printer("p1", "Micron", READY),
      loaded_filaments: [{ slot: 1, filament_color_id: FILAMENT_ID, label: LABEL, ...extra }],
    },
  ];

  it("shows the plate's filament and grams, and runs out from the plate's own grams", async () => {
    renderProduction(
      core({
        jobs: [RUNNING],
        printers: loadedWith({ spool_name: "S-11", remaining_grams: 15 }),
      }),
    );
    const plate = await card("Printing plate: running-plate.gcode");
    const fact = factIn(plate);
    expect(fact("Filament")).toBe(`${LABEL} · PLA · #1a1a1a`);
    expect(fact("Grams")).toBe("30 g (estimated)");
    await waitFor(() => expect(fact("Loaded spool run-out")).toBe("S-11 runs out at 50%"));
    expect(plate.textContent).toContain("Spool too light: S-11 has 15 g; this needs 30 g.");
  });

  it("says Unknown for the plate's filament, grams and run-out when the core leaves them out", async () => {
    renderProduction(
      core({ jobs: [job("running-plate", [[11, "bracket.stl"]])], printers: loadedWith({}) }),
    );
    const plate = await card("Printing plate: running-plate.gcode");
    const fact = factIn(plate);
    expect(fact("Filament")).toBe("Unknown");
    expect(fact("Grams")).toBe("Unknown");
    await waitFor(() => expect(fact("Loaded spool run-out")).toBe("Unknown"));
    expect(plate.textContent).not.toMatch(/Spool too light/);
  });

  it("warns of a wrong material from the core's facts", async () => {
    renderProduction(
      core({
        printers: [
          {
            ...printer("p1", "Micron", READY),
            loaded_filaments: [
              {
                slot: 0,
                filament_color_id: "spoolman:local:filament:9",
                label: "PETG Black",
                material: "PETG",
                color_hex: "#1a1a1a",
              },
            ],
          },
        ],
        shortfalls: ready([need({ material: "PLA", color_hex: "#1A1A1A" })]),
      }),
    );
    const failed = await card("Failed plate: failed-plate.gcode");
    await waitFor(() =>
      expect(within(failed).getByRole("list", { name: "Filament warnings" }).textContent).toContain(
        `Wrong material loaded: needs ${LABEL}; loaded Slot 0 PETG Black.`,
      ),
    );
  });

  it("checks the plate's own filament when the Plan's shortfalls name none of its Parts", async () => {
    renderProduction(
      core({
        jobs: [RUNNING],
        printers: loadedWith({ spool_name: "S-11", remaining_grams: 300 }),
        shortfalls: ready([]),
      }),
    );
    const plate = await card("Printing plate: running-plate.gcode");
    await waitFor(() => expect(factIn(plate)("Loaded spool run-out")).toBe("S-11 has enough"));
    expect(plate.textContent).toContain("Stock: Unknown. Spoolman has no row for this filament.");
  });

  it("says the Build has no accepted Plan when checking the plate's own filament", async () => {
    renderProduction(
      core({
        jobs: [RUNNING],
        printers: loadedWith({ spool_name: "S-11", remaining_grams: 300 }),
        shortfalls: { kind: "no_accepted_plan", profile_id: 2 },
      }),
    );
    const plate = await card("Printing plate: running-plate.gcode");
    await waitFor(() =>
      expect(plate.textContent).toContain(
        "Stock: Unknown. The Build has no accepted Plan, so its stock is not read.",
      ),
    );
    expect(plate.textContent).not.toContain("not read yet");
  });

  it("has no axe violations with the enriched facts shown", async () => {
    renderProduction(
      core({ jobs: [RUNNING], printers: loadedWith({ spool_name: "S-11", remaining_grams: 15 }) }),
    );
    const region = await panel();
    await within(region).findByText("Spool too light: S-11 has 15 g; this needs 30 g.");
    const results = await wcag(region);
    expect(results.violations).toEqual([]);
  });
});

describe("VirtualizedPartsList as a table body", () => {
  const items = Array.from({ length: 320 }, (_, i) => ({ id: i, name: `row-${i}` }));
  function Table() {
    return (
      <table aria-label="Parts">
        <thead>
          <tr>
            <th scope="col">Part</th>
            <th scope="col">Note</th>
          </tr>
        </thead>
        <VirtualizedPartsList
          as="tbody"
          columns={2}
          items={items}
          getKey={(item) => item.id}
          renderItem={(item) => (
            <tr>
              <th scope="row">{item.name}</th>
              <td>
                <input aria-label={`Note for ${item.name}`} />
              </td>
            </tr>
          )}
        />
      </table>
    );
  }

  it("renders a bounded window of 320 rows, then keeps a focused row mounted after it scrolls away", async () => {
    render(<Table />);
    const body = screen.getByRole("table", { name: "Parts" }).querySelector("tbody")!;
    expect(rowsOf(body).length).toBeLessThanOrEqual(Math.max(INITIAL_ROWS, 60));
    const input = screen.getByRole("textbox", { name: "Note for row-3" });
    fireEvent.change(input, { target: { value: "typed" } });
    act(() => input.focus());
    vi.spyOn(body, "getBoundingClientRect").mockReturnValue({
      top: -9000,
      bottom: 0,
      left: 0,
      right: 0,
      width: 0,
      height: 0,
      x: 0,
      y: -9000,
      toJSON: () => ({}),
    });
    await act(async () => {
      fireEvent.scroll(document);
      await new Promise((r) => requestAnimationFrame(() => r(null)));
    });
    await waitFor(() => expect(body.textContent).toContain("row-204"));
    expect(body.textContent).not.toContain("row-4");
    expect(screen.getByRole<HTMLInputElement>("textbox", { name: "Note for row-3" }).value).toBe(
      "typed",
    );
    const results = await axe.run(screen.getByRole("table"), {
      runOnly: {
        type: "tag",
        values: ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22a", "wcag22aa"],
      },
      rules: { "color-contrast": { enabled: false } },
    });
    expect(results.violations).toEqual([]);
  });

  it("renders every row of a short list without spacers", () => {
    render(
      <VirtualizedPartsList
        as="ul"
        aria-label="Short"
        items={items.slice(0, 5)}
        getKey={(item) => item.id}
        renderItem={(item) => <li>{item.name}</li>}
      />,
    );
    const list = screen.getByRole("list", { name: "Short" });
    expect(rowsOf(list)).toHaveLength(5);
    expect(list.querySelector("[data-spacer]")).toBeNull();
  });
});

describe("Loaded fact in the Overview's Filament section", () => {
  const BUILD: ProfileSummary = {
    id: 2,
    name: "Synthetic Build 02",
    order_number: null,
    special_request: null,
    part_count: 1,
    accepted_progress: { kind: "ready", total_units: 3, remaining_units: 1 },
    build_stale: false,
    freshness: { status: "current", accepted_input_set_id: 1, accepted_at: "2026-10-02T00:05:00Z" },
    archived_at: null,
    last_used_at: null,
    customer: null,
    due_date: null,
  };

  function renderOverview(printers: Printer[], spools: FleetSpoolList | null = null) {
    const fetchMock = vi.fn(async (path: string) => {
      if (path === "/health")
        return json(health([...FARM_ON, { module: "spoolman", state: "on" }]));
      if (path === "/api/v2/plans/2/filament-shortfalls") return json(ready([need()]));
      if (path === "/api/v2/spoolman/deductions") return json({ deductions: [] });
      if (path === "/api/v2/printers") return json({ printers });
      if (path === "/api/v2/plans/2") return json(BUILD);
      if (path === "/api/v2/plans/2/layers") return json({ profile_id: 2, layers: [] });
      if (path === "/api/v2/spools" && spools) return json(spools);
      return json({ status: 404 }, 404);
    });
    vi.stubGlobal("fetch", fetchMock);
    const router = createMemoryRouter(routes, { initialEntries: ["/builds/2"] });
    const queryClient = createQueryClient();
    queryClient.setDefaultOptions({
      queries: { ...queryClient.getDefaultOptions().queries, retry: false },
    });
    render(<App router={router} queryClient={queryClient} />);
  }
  const loadedFact = async () => {
    const section = await screen.findByRole("region", { name: "Filament" });
    await within(section).findByText("Loaded", { selector: "dt" });
    return () =>
      within(section).getByText("Loaded", { selector: "dt" }).nextElementSibling?.textContent;
  };

  it("names a mismatched loaded filament", async () => {
    renderOverview([
      {
        ...printer("p1", "Micron", READY),
        loaded_filaments: [
          { slot: 0, filament_color_id: "spoolman:local:filament:9", label: "PLA Red" },
        ],
      },
    ]);
    const fact = await loadedFact();
    await waitFor(() => expect(fact()).toContain("Not loaded"));
    expect(fact()).toContain("Micron: Wrong material or color loaded");
  });

  it("names the printer and slot holding the filament", async () => {
    renderOverview([
      {
        ...printer("p1", "Micron", READY),
        loaded_filaments: [{ slot: 2, filament_color_id: FILAMENT_ID, label: LABEL }],
      },
    ]);
    const fact = await loadedFact();
    await waitFor(() => expect(fact()).toBe("Micron, slot 2loaded now"));
  });

  it("adds the spool's name and grams left when the core reports them", async () => {
    renderOverview([
      {
        ...printer("p1", "Micron", READY),
        loaded_filaments: [
          {
            slot: 2,
            filament_color_id: FILAMENT_ID,
            label: LABEL,
            spool_name: "S-11",
            remaining_grams: 240,
          },
        ],
      },
    ]);
    const fact = await loadedFact();
    await waitFor(() => expect(fact()).toBe("Micron, slot 2 (S-11, 240 g left)loaded now"));
  });

  it("adds the spool's name and grams left from the Fleet Spools join (GRE-2232)", async () => {
    renderOverview(
      [
        {
          ...printer("p1", "Micron", READY),
          loaded_filaments: [{ slot: 2, filament_color_id: null, label: "", spool_id: SPOOL_ID }],
        },
      ],
      spoolsReady([fleetSpool({ filament_id: FILAMENT_ID, remaining_grams: 240 })]),
    );
    const fact = await loadedFact();
    await waitFor(() => expect(fact()).toBe("Micron, slot 2 (S-11, 240 g left)loaded now"));
  });

  it("says Unknown when the printer reports no slots", async () => {
    renderOverview([printer("p1", "Micron", READY)]);
    const fact = await loadedFact();
    await waitFor(() => expect(fact()).toMatch(/^Unknown/));
  });
});
