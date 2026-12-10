import type {
  CheckoffResultList,
  FilamentShortfalls,
  Health,
  ProfileSummary,
} from "@print-partner/rust-client";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import axe from "axe-core";
import { createMemoryRouter } from "react-router";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App, createQueryClient } from "../App";
import { routes } from "../routes";
import {
  checkFilament,
  runOutText,
  warningText,
  type LoadedSlot,
  type RequiredFilament,
} from "./filamentWarnings";
import { printer, READY, type Printer } from "./sendQueueFake.test-utils";
import { INITIAL_ROWS, VirtualizedPartsList } from "./VirtualizedPartsList";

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
}: { jobs?: Job[]; printers?: Printer[]; shortfalls?: FilamentShortfalls } = {}) {
  return vi.fn(async (path: string, init?: RequestInit) => {
    if (init?.method && init.method !== "GET") throw new Error(`unexpected write ${path}`);
    if (path === "/health") return json(health(FARM_ON));
    if (path === "/api/v2/printers") return json({ printers });
    if (path === "/api/v2/printer-send-queue") return json({ items: [] });
    if (path === "/api/v2/printer-checkoff") return json({ results: jobs });
    if (path === "/api/v2/plans/2/filament-shortfalls") return json(shortfalls);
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
    const results = await axe.run(region, {
      runOnly: {
        type: "tag",
        values: ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22a", "wcag22aa"],
      },
      rules: { "color-contrast": { enabled: false } },
    });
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

  function renderOverview(printers: Printer[]) {
    const fetchMock = vi.fn(async (path: string) => {
      if (path === "/health")
        return json(health([...FARM_ON, { module: "spoolman", state: "on" }]));
      if (path === "/api/v2/plans/2/filament-shortfalls") return json(ready([need()]));
      if (path === "/api/v2/spoolman/deductions") return json({ deductions: [] });
      if (path === "/api/v2/printers") return json({ printers });
      if (path === "/api/v2/plans/2") return json(BUILD);
      if (path === "/api/v2/plans/2/layers") return json({ profile_id: 2, layers: [] });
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

  it("says Unknown when the printer reports no slots", async () => {
    renderOverview([printer("p1", "Micron", READY)]);
    const fact = await loadedFact();
    await waitFor(() => expect(fact()).toMatch(/^Unknown/));
  });
});
