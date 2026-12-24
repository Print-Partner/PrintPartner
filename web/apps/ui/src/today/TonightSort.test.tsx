import type {
  CheckoffResultList,
  FarmPrinterList,
  FirstRunStatus,
  FleetSpoolList,
  Health,
  TaskFeed,
} from "@print-partner/rust-client";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import axe from "axe-core";
import { createMemoryRouter, MemoryRouter } from "react-router";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App, createQueryClient } from "../App";
import { fleetSpool, SPOOL_ID, SPOOLS_OFF, spoolsReady } from "../core/spools.test-utils";
import { OFFLINE_REASON } from "../frame/connection";
import { routes } from "../routes";
import { HOLD_MS, MOVE_MS, RESORT_BUDGET_MS, TonightTaskList } from "./TonightTaskList";
import { compareTonight, tonightItems, type TonightItem } from "./tonightSort";

type Result = CheckoffResultList["results"][number];
type Printer = FarmPrinterList["printers"][number];
type Task = TaskFeed["tasks"][number];
type Display = Printer["state"]["display"];

const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });

const EXECUTION: Record<Display, Printer["state"]["execution"]> = {
  printing: "printing",
  bed_to_clear: "idle",
  ready: "idle",
  paused: "paused",
  failed: "failed",
  unreachable: "unreachable",
  not_set_up: "not_set_up",
  manual: "manual",
  unknown: "unknown",
};

const printer = (
  id: string,
  name: string,
  display: Display,
  extra: Partial<Printer> = {},
): Printer => ({
  id,
  name,
  model: "Voron 2.4",
  integration: { id: "sim-moonraker", kind: "moonraker", connection: "c0de" },
  state: {
    execution: EXECUTION[display],
    bed_clear: display === "bed_to_clear" ? "needs_clearing" : "clear",
    display,
  },
  reason: display === "unreachable" ? "unreachable" : null,
  last_heard_at: null,
  progress_percent: null,
  loaded_filaments: [],
  ...extra,
});

const result = (id: string, printerId: string, extra: Partial<Result> = {}): Result => ({
  id,
  profile_id: 22,
  printer_id: printerId,
  integration_id: "sim-moonraker",
  filename: `${id}.gcode`,
  state: "awaiting_verify",
  host_outcome: "success",
  created_at: "2026-11-05T18:00:00.000Z",
  completed_at: "2026-11-05T19:00:00.000Z",
  applied_at: null,
  unit_count: 1,
  units: [{ part_id: 1, unit_index: 0, part_filename: "bracket.stl" }],
  resolved_unit_count: 0,
  resolved_units: [],
  ...extra,
});

const task = (planId: number, buildName: string): Task => ({
  plan_id: planId,
  build_name: buildName,
  attention: false,
  due_date: null,
  rank_reason: `${buildName} is due first`,
  next_action: {
    kind: "prepare_production",
    label: "Prepare production",
    reason: "Plates are ready",
    stage_id: "production",
    target: { plan_id: planId, draft_id: null, tab: "production" },
    draft_id: null,
    unit_count: null,
    item_count: null,
    issue_count: null,
  },
});

const HEALTH: Health = {
  ok: true,
  authenticated: true,
  authentication_required: true,
  capabilities: [],
  multi_user: false,
  registration_open: false,
  modules: [{ module: "farm", state: "on" }],
};

const FRESH: FirstRunStatus = {
  data_state: "fresh",
  import_summary: null,
  sharing_off: true,
  explicit_listener: false,
};

/** A fleet in every tier, listed out of order, plus a ready printer that never shows. */
const FLEET = (): Printer[] => [
  printer("p-print", "Annex", "printing", { progress_percent: 42 }),
  printer("p-bed", "Voron 2.4", "bed_to_clear"),
  printer("p-ready", "Ender", "ready"),
  printer("p-pause", "Trident", "paused", { progress_percent: 61 }),
  printer("p-down", "Prusa", "unreachable", { last_heard_at: "2026-11-05T17:00:00.000Z" }),
  printer("p-fail", "Bambu", "failed"),
];

const RESULTS = (): Result[] => [
  result("link-bed", "p-bed"),
  result("link-fail", "p-fail", { state: "host_failed", host_outcome: "failed", profile_id: 31 }),
];

function fakeCore({
  printers = FLEET(),
  results = RESULTS(),
  tasks = [task(19, "Build 19")],
  spools = null,
}: {
  printers?: Printer[];
  results?: Result[];
  tasks?: Task[];
  spools?: FleetSpoolList | null;
} = {}) {
  const state = { printers, results, tasks, down: false };
  const fetchMock = vi.fn(async (path: string) => {
    if (state.down) throw new TypeError("Failed to fetch");
    if (path === "/health") return json(HEALTH);
    if (path === "/api/v2/printer-checkoff") return json({ results: state.results });
    if (path === "/api/v2/printers") return json({ printers: state.printers });
    if (path === "/api/v2/tasks") return json({ tasks: state.tasks, unavailable: [] });
    if (path === "/api/v2/first-run") return json(FRESH);
    if (path === "/api/v1/sources") return json({ sources: [] });
    if (path === "/api/v2/plans") return json({ profiles: [] });
    if (path === "/api/v2/spools" && spools) return json(spools);
    return json({ title: "Not Found" }, 404);
  });
  return { fetchMock, state };
}

function renderToday(core: ReturnType<typeof fakeCore>) {
  vi.stubGlobal("fetch", core.fetchMock);
  const router = createMemoryRouter(routes, { initialEntries: ["/today"] });
  return render(<App router={router} queryClient={createQueryClient()} />);
}

const wcag = (el: Element) =>
  axe.run(el, {
    runOnly: {
      type: "tag",
      values: ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22a", "wcag22aa"],
    },
  });

const tonightList = () => screen.findByRole("list", { name: "Tonight's printers" });
const names = (list: HTMLElement) =>
  [...list.querySelectorAll(".pp-tonight-name")].map((n) => n.textContent);

function stubReducedMotion(reduce: boolean) {
  vi.stubGlobal(
    "matchMedia",
    vi.fn((query: string) => ({
      matches: reduce && query === "(prefers-reduced-motion: reduce)",
      media: query,
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
    })),
  );
}

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe("Tonight severity order", () => {
  it("puts failed and unreachable first, then paused, bed to clear, and printing", () => {
    const items = tonightItems(FLEET(), RESULTS());
    expect(items.map((i) => [i.printer, i.severity])).toEqual([
      ["Bambu", "failed"],
      ["Prusa", "failed"],
      ["Trident", "paused"],
      ["Voron 2.4", "bed_to_clear"],
      ["Annex", "printing"],
    ]);
    expect(items.map((i) => i.action.label)).toEqual([
      "Re-queue",
      "Inspect",
      "Inspect",
      "Clear bed",
      "Inspect",
    ]);
  });

  it("builds each Why from what the core reported", () => {
    const why = Object.fromEntries(tonightItems(FLEET(), RESULTS()).map((i) => [i.printer, i]));
    expect(why.Bambu!.why).toBe("The printer reported link-fail.gcode as failed.");
    expect(why.Bambu!.action.to).toBe("/builds/31/checkoff");
    expect(why.Prusa!.why).toBe(
      "Unreachable: Print Partner could not reach it. Last heard 2026-11-05T17:00:00.000Z.",
    );
    expect(why.Trident!.why).toBe("The printer reports its print paused at 61%.");
    expect(why["Voron 2.4"]!.why).toBe(
      "link-bed.gcode finished 2026-11-05T19:00:00.000Z and its units wait for a check.",
    );
    expect(why["Voron 2.4"]!.action.to).toBe("/builds/22/checkoff");
    expect(why.Annex!.why).toBe("The printer reports a print running at 42%.");
  });

  it("orders a spool-too-light tile between bed to clear and printing", () => {
    const tile = (id: string, severity: TonightItem["severity"]): TonightItem => ({
      id,
      printer: id,
      severity,
      status: severity,
      action: { label: "Swap spool", to: "/farm" },
      why: "",
    });
    const sorted = [
      tile("a", "printing"),
      tile("b", "spool_light"),
      tile("c", "bed_to_clear"),
      tile("d", "failed"),
    ].sort(compareTonight);
    expect(sorted.map((t) => t.severity)).toEqual([
      "failed",
      "bed_to_clear",
      "spool_light",
      "printing",
    ]);
  });

  it("shows the printers by severity on Today, before the ranked Build tasks", async () => {
    renderToday(fakeCore());
    const list = await tonightList();
    await waitFor(() =>
      expect(names(list)).toEqual(["Bambu", "Prusa", "Trident", "Voron 2.4", "Annex"]),
    );
    const ranked = await screen.findByRole("list", { name: "Ranked tasks" });
    expect(list.compareDocumentPosition(ranked) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    const link = within(list).getByRole("link", { name: "Clear bed Voron 2.4" });
    expect(link.getAttribute("href")).toBe("/builds/22/checkoff");
  });
});

/** A running printer with a spool the core weighed, and its watching print of 120 g. */
const LIGHT = (remaining: number | null | undefined, extra: Partial<Printer> = {}) => ({
  printers: [
    printer("p-run", "Annex", "printing", {
      progress_percent: 50,
      result_id: "link-run",
      loaded_filaments: [
        {
          slot: 2,
          filament_color_id: "bambu-pla-basic-black",
          label: "PLA Black",
          ...(remaining === undefined ? {} : { remaining_grams: remaining }),
          spool_name: "S-11",
        },
      ],
      ...extra,
    }),
  ],
  results: [
    result("link-run", "p-run", {
      state: "watching",
      host_outcome: null,
      completed_at: null,
      grams: 120,
      filament_color_id: "bambu-pla-basic-black",
    }),
  ],
});

describe("Tonight spool too light (BE-2 reads)", () => {
  it("lands a running printer in spool_light with Swap spool when its spool cannot finish", () => {
    const { printers, results } = LIGHT(40);
    const [item] = tonightItems(printers, results);
    expect(item).toMatchObject({
      severity: "spool_light",
      status: "Spool too light",
      action: { label: "Swap spool", to: "/farm" },
    });
    expect(item!.why).toBe(
      "S-11 has 40 g left; the rest of link-run.gcode needs about 60 g. The printer reports a print running at 50%.",
    );
  });

  it("keeps a printer in printing when its spool has enough for the rest", () => {
    const { printers, results } = LIGHT(60);
    expect(tonightItems(printers, results)[0]!.severity).toBe("printing");
  });

  it("never emits spool_light when the core leaves remaining_grams out or null", () => {
    for (const remaining of [undefined, null]) {
      const { printers, results } = LIGHT(remaining);
      const [item] = tonightItems(printers, results);
      expect(item!.severity).toBe("printing");
      expect(item!.action.label).toBe("Inspect");
      expect(item!.why).not.toMatch(/ g /);
    }
  });

  it("never emits spool_light when the print's grams or filament are not recorded", () => {
    const { printers, results } = LIGHT(5);
    const noGrams = [{ ...results[0]!, grams: null }];
    const noFilament = [{ ...results[0]!, filament_color_id: null }];
    expect(tonightItems(printers, noGrams)[0]!.severity).toBe("printing");
    expect(tonightItems(printers, noFilament)[0]!.severity).toBe("printing");
  });

  it("names the slot when the core reports no spool name, and uses the whole print without progress", () => {
    const { printers, results } = LIGHT(100, { progress_percent: null });
    printers[0]!.loaded_filaments[0]!.spool_name = null;
    expect(tonightItems(printers, results)[0]!.why).toMatch(
      /^Slot 2 has 100 g left; the rest of link-run\.gcode needs about 120 g\./,
    );
  });

  it("states the running file, start and times only when the core reports them", () => {
    const facts = tonightItems(
      [
        printer("p-run", "Annex", "printing", {
          progress_percent: 42,
          active_filename: "plate_3.gcode",
          started_at: "2026-11-05T17:00:00.000Z",
          elapsed_seconds: 3900,
          remaining_seconds: 1800,
        }),
        printer("p-pause", "Trident", "paused", {
          active_filename: "lid.gcode",
          remaining_seconds: 30,
        }),
      ],
      [],
    );
    expect(facts.map((i) => i.why)).toEqual([
      "The printer reports lid.gcode paused; under a minute left.",
      "The printer reports plate_3.gcode running at 42%; started 2026-11-05T17:00:00.000Z, 1 h 5 min in, 30 min left.",
    ]);
    expect(tonightItems([printer("p-run", "Annex", "printing")], [])[0]!.why).toBe(
      "The printer reports a print running.",
    );
  });

  it("re-queues the failed result the printer names, not only the newest one", () => {
    const items = tonightItems(
      [printer("p-fail", "Bambu", "failed", { result_id: "old" })],
      [
        result("old", "p-fail", { state: "host_failed", host_outcome: "failed", profile_id: 7 }),
        result("new", "p-fail", {
          state: "host_failed",
          host_outcome: "failed",
          profile_id: 8,
          created_at: "2026-11-06T18:00:00.000Z",
        }),
      ],
    );
    expect(items[0]!.action.to).toBe("/builds/7/checkoff");
  });

  it("shows a Swap spool link on Today, with no axe violations", async () => {
    const { printers, results } = LIGHT(40);
    const tasks = [task(19, "Build 19"), task(20, "Build 20")];
    const { container } = renderToday(fakeCore({ printers, results, tasks }));
    const list = await tonightList();
    const swap = await within(list).findByRole("link", { name: "Swap spool Annex" });
    expect(swap.getAttribute("href")).toBe("/farm");
    const row = swap.closest("li")!;
    expect(within(row).getByRole("button", { name: "Cancel print on Annex" })).toBeTruthy();
    fireEvent.click(within(list).getByRole("button", { name: "Why Annex is spool too light" }));
    await screen.findByRole("list", { name: "Ranked tasks" });
    const audit = await wcag(container);
    expect(audit.violations).toEqual([]);
  });
});

describe("Tonight spool too light from the Fleet Spools join (GRE-2232)", () => {
  /** The farm read stores only the slot's spool_id; Spoolman knows its grams. */
  const stored = () => {
    const { printers, results } = LIGHT(undefined);
    printers[0]!.loaded_filaments = [
      {
        slot: 2,
        filament_color_id: "bambu-pla-basic-black",
        label: "PLA Black",
        spool_id: SPOOL_ID,
      },
    ];
    return { printers, results };
  };

  it("shows Swap spool when the joined spool cannot finish the print", async () => {
    const spools = spoolsReady([fleetSpool({ remaining_grams: 40 })]);
    renderToday(fakeCore({ ...stored(), spools }));
    const list = await tonightList();
    expect(await within(list).findByRole("link", { name: "Swap spool Annex" })).toBeTruthy();
    fireEvent.click(within(list).getByRole("button", { name: "Why Annex is spool too light" }));
    expect(list.textContent).toContain("S-11 has 40 g left");
  });

  it("stays Printing when Spoolman is off, unreadable, or has enough", async () => {
    for (const spools of [SPOOLS_OFF, null, spoolsReady([fleetSpool({ remaining_grams: 500 })])]) {
      const core = fakeCore({ ...stored(), spools });
      renderToday(core);
      const list = await tonightList();
      await waitFor(() =>
        expect(core.fetchMock.mock.calls.some(([p]) => p === "/api/v2/spools")).toBe(true),
      );
      await act(() => new Promise((r) => setTimeout(r, 50)));
      expect(within(list).queryByRole("link", { name: "Swap spool Annex" })).toBeNull();
      cleanup();
    }
  });
});

describe("Tonight current print (review round 1)", () => {
  it("never borrows another watching result when the printer's result_id is not in the read", () => {
    const { printers, results } = LIGHT(5);
    const stale = [{ ...results[0]!, id: "older-link" }];
    expect(tonightItems(printers, stale)[0]!.severity).toBe("printing");
  });

  it("never matches an older watching link to a print the printer names without a result", () => {
    const { printers, results } = LIGHT(5, {
      result_id: undefined,
      active_filename: "external.gcode",
    });
    const [item] = tonightItems(printers, results);
    expect(item!.severity).toBe("printing");
    expect(item!.why).toBe("The printer reports external.gcode running at 50%.");
  });

  it("uses the newest watching result when the printer names neither a result nor a file", () => {
    const { printers, results } = LIGHT(5, { result_id: undefined, active_filename: "  " });
    expect(tonightItems(printers, results)[0]!.severity).toBe("spool_light");
  });

  it("judges a light spool by the fullest slot holding the same filament", () => {
    const { printers, results } = LIGHT(5);
    const slot = printers[0]!.loaded_filaments[0]!;
    const withSibling = (sibling: Partial<typeof slot>) => [
      { ...printers[0]!, loaded_filaments: [slot, { ...slot, slot: 3, ...sibling }] },
    ];
    expect(tonightItems(withSibling({ remaining_grams: 500 }), results)[0]!.severity).toBe(
      "printing",
    );
    expect(tonightItems(withSibling({ remaining_grams: undefined }), results)[0]!.severity).toBe(
      "printing",
    );
    expect(tonightItems(withSibling({ remaining_grams: 10 }), results)[0]!.why).toMatch(
      /^S-11 has 10 g left/,
    );
  });

  it("names the slot when the core sends a blank spool name", () => {
    const { printers, results } = LIGHT(5);
    printers[0]!.loaded_filaments[0]!.spool_name = "  ";
    expect(tonightItems(printers, results)[0]!.why).toMatch(/^Slot 2 has 5 g left/);
  });
});

describe("Tonight Why disclosure", () => {
  it("opens and closes the core's reason", async () => {
    renderToday(fakeCore());
    const list = await tonightList();
    const why = await within(list).findByRole("button", { name: "Why Trident is paused" });
    const panel = document.getElementById(why.getAttribute("aria-controls")!)!;
    expect(why.getAttribute("aria-expanded")).toBe("false");
    expect(panel.hidden).toBe(true);
    fireEvent.click(why);
    expect(why.getAttribute("aria-expanded")).toBe("true");
    expect(panel.hidden).toBe(false);
    expect(panel.textContent).toBe("The printer reports its print paused at 61%.");
    fireEvent.click(why);
    expect(why.getAttribute("aria-expanded")).toBe("false");
    expect(panel.hidden).toBe(true);
  });
});

describe("Tonight re-sort", () => {
  const items = (printers: Printer[]) => tonightItems(printers, RESULTS());
  const before = () => items(FLEET());
  // Bambu's failure resolved to ready: it leaves the list.
  const after = () =>
    items(FLEET().map((p) => (p.id === "p-fail" ? printer("p-fail", "Bambu", "ready") : p)));
  const renderList = (list: TonightItem[]) =>
    render(
      <MemoryRouter>
        <TonightTaskList items={list} />
      </MemoryRouter>,
    );
  const rerenderList = (view: ReturnType<typeof renderList>, list: TonightItem[]) =>
    view.rerender(
      <MemoryRouter>
        <TonightTaskList items={list} />
      </MemoryRouter>,
    );
  const list = () => screen.getByRole("list", { name: "Tonight's printers" });
  const row = (name: string) =>
    [...list().querySelectorAll<HTMLElement>(".pp-tonight-row")].find(
      (r) => r.querySelector(".pp-tonight-name")?.textContent === name,
    );

  it("holds a resolved tile's slot height briefly, then re-sorts within 1 s", () => {
    stubReducedMotion(false);
    vi.useFakeTimers();
    vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockReturnValue({
      height: 56,
      top: 0,
    } as DOMRect);
    const view = renderList(before());
    const why = within(row("Prusa")!).getByRole("button", { name: /^Why/ });
    why.focus();
    act(() => rerenderList(view, after()));

    // Held: the old order stays, the resolved tile keeps its height, focus stays put.
    expect(list().dataset.sortState).toBe("holding");
    expect(names(list())).toEqual(["Bambu", "Prusa", "Trident", "Voron 2.4", "Annex"]);
    expect(row("Bambu")!.dataset.phase).toBe("resolving");
    expect(row("Bambu")!.style.minHeight).toBe("56px");
    act(() => vi.advanceTimersByTime(HOLD_MS - 1));
    expect(names(list())).toHaveLength(5);

    act(() => vi.advanceTimersByTime(1));
    expect(names(list())).toEqual(["Prusa", "Trident", "Voron 2.4", "Annex"]);
    expect(list().dataset.sortState).toBe("moving");
    expect(document.activeElement).toBe(why);

    act(() => vi.advanceTimersByTime(MOVE_MS));
    expect(list().dataset.sortState).toBe("settled");
    expect(HOLD_MS + MOVE_MS).toBeLessThanOrEqual(RESORT_BUDGET_MS);
    expect(HOLD_MS).toBeGreaterThanOrEqual(180);
    expect(HOLD_MS).toBeLessThanOrEqual(250);
  });

  it("holds a tile that changes tier, then moves it to its new place", () => {
    stubReducedMotion(false);
    vi.useFakeTimers();
    const view = renderList(before());
    const paused = FLEET().map((p) =>
      p.id === "p-print" ? printer("p-print", "Annex", "paused") : p,
    );
    act(() => rerenderList(view, items(paused)));
    expect(row("Annex")!.dataset.phase).toBe("resolving");
    expect(names(list()).at(-1)).toBe("Annex");
    act(() => vi.advanceTimersByTime(HOLD_MS));
    act(() => vi.advanceTimersByTime(RESORT_BUDGET_MS - HOLD_MS));
    expect(names(list())).toEqual(["Bambu", "Prusa", "Annex", "Trident", "Voron 2.4"]);
    expect(list().dataset.sortState).toBe("settled");
  });

  it("reorders at once with reduced motion", () => {
    stubReducedMotion(true);
    vi.useFakeTimers();
    const view = renderList(before());
    expect(list().dataset.motion).toBe("reduced");
    act(() => rerenderList(view, after()));
    expect(names(list())).toEqual(["Prusa", "Trident", "Voron 2.4", "Annex"]);
    expect(list().dataset.sortState).toBe("settled");
    expect(list().querySelector("[data-phase=resolving]")).toBeNull();
  });
});

describe("Tonight re-sort edge cases", () => {
  const items = (printers: Printer[]) => tonightItems(printers, RESULTS());
  const fleet = () => items(FLEET());
  // Annex goes from printing to paused, so React moves the Trident and Voron rows below it.
  const annexPaused = () =>
    items(FLEET().map((p) => (p.id === "p-print" ? printer("p-print", "Annex", "paused") : p)));
  const view = (list: TonightItem[]) => (
    <MemoryRouter>
      <TonightTaskList items={list} />
    </MemoryRouter>
  );
  const list = () => screen.getByRole("list", { name: "Tonight's printers" });
  // Browsers blur a focused control whose node is moved; jsdom keeps its focus.
  const dropFocusOnMove = () => {
    const insertBefore = Node.prototype.insertBefore;
    const appendChild = Node.prototype.appendChild;
    const blurIfMoved = (node: Node) => {
      const active = document.activeElement;
      if (node.isConnected && active instanceof HTMLElement && node.contains(active)) active.blur();
    };
    vi.spyOn(Node.prototype, "insertBefore").mockImplementation(function <T extends Node>(
      this: Node,
      node: T,
      child: Node | null,
    ) {
      blurIfMoved(node);
      return insertBefore.call(this, node, child) as T;
    });
    vi.spyOn(Node.prototype, "appendChild").mockImplementation(function <T extends Node>(
      this: Node,
      node: T,
    ) {
      blurIfMoved(node);
      return appendChild.call(this, node) as T;
    });
  };

  it("ends the hold when the change reverts before the hold is over", () => {
    stubReducedMotion(false);
    vi.useFakeTimers();
    vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockReturnValue({
      height: 56,
      top: 0,
    } as DOMRect);
    const rendered = render(view(fleet()));
    act(() => rendered.rerender(view(annexPaused())));
    expect(list().dataset.sortState).toBe("holding");
    act(() => vi.advanceTimersByTime(HOLD_MS / 2));
    act(() => rendered.rerender(view(fleet())));
    expect(list().dataset.sortState).toBe("settled");
    expect(list().querySelector("[data-phase=resolving]")).toBeNull();
    expect(list().querySelector<HTMLElement>("[style*=min-height]")).toBeNull();
    act(() => vi.advanceTimersByTime(RESORT_BUDGET_MS));
    expect(names(list())).toEqual(["Bambu", "Prusa", "Trident", "Voron 2.4", "Annex"]);
    expect(list().dataset.sortState).toBe("settled");
  });

  it.each([true, false])(
    "keeps focus on a control in a moved row (reduced motion %s)",
    (reduce) => {
      stubReducedMotion(reduce);
      vi.useFakeTimers();
      const rendered = render(view(fleet()));
      const why = screen.getByRole("button", { name: "Why Trident is paused" });
      why.focus();
      dropFocusOnMove();
      act(() => rendered.rerender(view(annexPaused())));
      act(() => vi.advanceTimersByTime(HOLD_MS));
      expect(names(list())).toEqual(["Bambu", "Prusa", "Annex", "Trident", "Voron 2.4"]);
      expect(document.activeElement).toBe(why);
    },
  );

  it("sizes rows by border box, so a held min-height does not grow the row", () => {
    const css = readFileSync(
      join(dirname(fileURLToPath(import.meta.url)), "tonight-sort.css"),
      "utf8",
    );
    const row = /\.pp-tonight-row \{([^}]*)\}/.exec(css)?.[1] ?? "";
    expect(row).toMatch(/box-sizing:\s*border-box;/);
  });
});

describe("Tonight offline and first run", () => {
  it("keeps write actions aria-disabled with the reason and read links active", async () => {
    const core = fakeCore();
    vi.useFakeTimers({ shouldAdvanceTime: true });
    renderToday(core);
    const list = await tonightList();
    await within(list).findByRole("link", { name: "Clear bed Voron 2.4" });
    core.state.down = true;
    await act(() => vi.advanceTimersByTimeAsync(31_000));
    const banner = await waitFor(() => {
      const found = document.querySelector<HTMLElement>('.pp-banner[data-kind="offline"]');
      expect(found).toBeTruthy();
      return found!;
    });
    expect(banner.textContent).toContain(OFFLINE_REASON);
    expect(banner.textContent).toContain("Showing what was loaded at");
    expect(banner.querySelector("time")).toBeTruthy();

    const confirm = screen.getByRole("button", { name: "Confirm Voron 2.4 bed" });
    expect(confirm.getAttribute("aria-disabled")).toBe("true");
    const reason = document.getElementById(confirm.getAttribute("aria-describedby")!);
    expect(reason?.textContent).toBe(OFFLINE_REASON);

    const link = within(list).getByRole("link", { name: "Clear bed Voron 2.4" });
    expect(link.getAttribute("aria-disabled")).toBeNull();
    expect(link.getAttribute("href")).toBe("/builds/22/checkoff");
    const why = within(list).getByRole("button", { name: "Why Voron 2.4 is bed to clear" });
    fireEvent.click(why);
    expect(why.getAttribute("aria-expanded")).toBe("true");
  });

  it("shows the first-run Setup prompt and no Tonight list on a fresh install", async () => {
    renderToday(fakeCore({ printers: [], results: [], tasks: [] }));
    expect(await screen.findByRole("region", { name: "First-run setup" })).toBeTruthy();
    expect(screen.getByRole("link", { name: "Open first-run setup" })).toBeTruthy();
    expect(screen.queryByRole("heading", { name: "Tonight" })).toBeNull();
  });
});

describe("Tonight accessibility", () => {
  it("has no axe violations with a Why open", async () => {
    const { container } = renderToday(fakeCore());
    const list = await tonightList();
    fireEvent.click(await within(list).findByRole("button", { name: "Why Bambu is failed" }));
    await screen.findByRole("list", { name: "Ranked tasks" });
    const audit = await wcag(container);
    expect(audit.violations).toEqual([]);
  });
});

describe("GRE-2236 Re-queue a failed plate from Tonight", () => {
  const newer = (state: Result["state"], extra: Partial<Result> = {}) =>
    result("newer", "p-fail", { state, created_at: "2026-11-06T12:00:00.000Z", ...extra });
  const unitless = (extra: Partial<ReturnType<typeof send>>) => ({
    ...send("done", "s9", 99),
    filename: "other.gcode",
    unit_count: 0,
    updated_at: "2026-11-06T12:00:00.000Z",
    ...extra,
  });
  const send = (
    state: "error" | "queued" | "sending" | "done" | "cancelled",
    id: string,
    profile = 31,
  ) => ({
    id,
    filename: "link-fail.gcode",
    printer_id: "p-fail",
    profile_id: profile,
    state,
    start: true,
    wait_for_idle: false,
    unit_count: 1,
    created_at: "2026-11-05T17:00:00.000Z",
    updated_at: "2026-11-05T18:00:00.000Z",
    error: "Print failed",
    upload_job_id: null,
    outcome_unknown: false,
  });

  function withQueue(
    listed: boolean,
    {
      profile = 31,
      versioned = true,
      more = [] as ReturnType<typeof send>[],
      later = [] as Result[],
    } = {},
  ) {
    const core = fakeCore();
    core.state.results.push(...later);
    const queue: { items: ReturnType<typeof send>[]; version?: number } = {
      items: listed ? [send("error", "s1", profile), ...more] : more,
      version: versioned ? 4 : undefined,
    };
    const posts: { path: string; body: unknown }[] = [];
    const base = core.fetchMock.getMockImplementation()!;
    core.fetchMock.mockImplementation(async (path: string, init?: RequestInit) => {
      if (init?.method === "POST") {
        posts.push({ path, body: JSON.parse(String(init.body)) });
        if (path.endsWith("/requeue")) {
          queue.items = [...queue.items, send("queued", "s2")];
          queue.version = 5;
          return json({ item: send("queued", "s2"), version: 5, undo_token: "tok-t" });
        }
        queue.items = queue.items.filter((i) => i.id !== "s2");
        return json({ ...queue, version: 6 });
      }
      if (path === "/api/v2/printer-send-queue") return json(queue);
      return base(path);
    });
    renderToday(core);
    return { posts, queue, printers: core.state.printers };
  }

  it("re-queues with Q, keeps the bed as it is, and Ctrl+Z takes it back", async () => {
    const { posts, printers } = withQueue(true);
    const list = await tonightList();
    const button = await within(list).findByRole("button", { name: "Re-queue Bambu" });
    expect(within(list).queryByRole("link", { name: "Re-queue Bambu" })).toBeNull();
    fireEvent.keyDown(button, { key: "q" });
    const said = "link-fail.gcode re-queued on Bambu · 1 unit. Undo with Ctrl+Z.";
    await waitFor(() => expect(screen.getAllByText(said)).toHaveLength(1));
    expect(posts).toEqual([
      { path: "/api/v2/printer-send-queue/items/s1/requeue", body: { expected_version: 4 } },
    ]);
    expect(printers.find((p) => p.id === "p-fail")?.state.display).toBe("failed");
    expect((await wcag(list)).violations).toEqual([]);
    fireEvent.keyDown(document.body, { key: "z", ctrlKey: true });
    await screen.findByText("Undone: Re-queued link-fail.gcode on Bambu");
    expect(posts.at(-1)).toEqual({
      path: "/api/v2/printer-send-queue/undo",
      body: { undo_token: "tok-t" },
    });
  });

  it("re-queues the failed send, not a newer removed one with the same printer, Build and file", async () => {
    const removed = { ...send("cancelled", "s0"), updated_at: "2026-11-06T09:00:00.000Z" };
    const { posts } = withQueue(true, { more: [removed] });
    const button = await within(await tonightList()).findByRole("button", {
      name: "Re-queue Bambu",
    });
    fireEvent.keyDown(button, { key: "Q", shiftKey: true });
    fireEvent.click(button, { detail: 2 });
    fireEvent.click(button, { detail: 1 });
    await screen.findByText(/re-queued on Bambu/);
    expect(posts.map((p) => p.path)).toEqual(["/api/v2/printer-send-queue/items/s1/requeue"]);
  });

  it.each([
    ["the queue no longer lists the failed send", false, {}],
    ["only a removed send matches", false, { more: [send("cancelled", "s0")] }],
    ["the same file name was sent for another Build", true, { profile: 99 }],
    ["two sent sends match", true, { more: [send("done", "s3")] }],
    // The core names no result for a failed printer, so link-fail may not be the failed print.
    ["a newer print there is verified", true, { later: [newer("verified")] }],
    ["a newer print there awaits a check", true, { later: [newer("awaiting_verify")] }],
    ["a newer print there was dismissed", true, { later: [newer("dismissed")] }],
    [
      "a print uploaded before it was started after it",
      true,
      {
        later: [
          newer("verified", {
            created_at: "2026-11-01T10:00:00.000Z",
            started_at: "2026-11-06T10:20:00.000Z",
            completed_at: "2026-11-06T11:00:00.000Z",
          }),
        ],
      },
    ],
    [
      "the print there was cancelled, not failed",
      true,
      {
        later: [
          newer("host_failed", {
            host_outcome: "cancelled",
            filename: "link-fail.gcode",
            profile_id: 31,
          }),
        ],
      },
    ],
    ["a later send there has no Checkoff units", true, { more: [unitless({})] }],
    [
      "the failed send is gone and the same file was sent again after it",
      false,
      { more: [{ ...send("error", "s4"), created_at: "2026-11-06T10:00:00.000Z" }] },
    ],
    [
      "the failed send is gone and a send of the same file has no Checkoff units",
      false,
      { more: [unitless({ profile_id: 31, filename: "link-fail.gcode" })] },
    ],
    [
      "a later send there without units may have arrived",
      true,
      { more: [unitless({ state: "error", outcome_unknown: true })] },
    ],
  ])("keeps the Checkoff link when %s", async (_, listed, options) => {
    const { posts } = withQueue(listed, options);
    const list = await tonightList();
    await waitFor(() =>
      expect(within(list).getByRole("link", { name: "Re-queue Bambu" }).getAttribute("href")).toBe(
        "/builds/31/checkoff",
      ),
    );
    expect(within(list).queryByRole("button", { name: "Re-queue Bambu" })).toBeNull();
    fireEvent.keyDown(within(list).getByRole("link", { name: "Re-queue Bambu" }), { key: "q" });
    expect(posts).toEqual([]);
  });

  it("re-queues the failed print that ran last, not the one uploaded last", async () => {
    const { posts } = withQueue(true, {
      later: [
        newer("host_failed", {
          created_at: "2026-11-01T10:00:00.000Z",
          started_at: "2026-11-06T10:20:00.000Z",
          filename: "early.gcode",
          profile_id: 12,
        }),
      ],
      more: [
        {
          ...send("error", "s5", 12),
          filename: "early.gcode",
          created_at: "2026-11-01T09:00:00.000Z",
        },
      ],
    });
    const list = await tonightList();
    fireEvent.click(await within(list).findByRole("button", { name: "Re-queue Bambu" }));
    await screen.findByText(/early\.gcode re-queued on Bambu/);
    expect(posts.map((p) => p.path)).toEqual(["/api/v2/printer-send-queue/items/s5/requeue"]);
  });

  it("does not read the queue for a printer that is only unreachable", async () => {
    const core = fakeCore({ printers: [printer("p-down", "Prusa", "unreachable")], results: [] });
    renderToday(core);
    await tonightList();
    expect(core.fetchMock.mock.calls.map(([path]) => path)).not.toContain(
      "/api/v2/printer-send-queue",
    );
  });

  it("offers Re-queue once a send that was Sending has failed", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const { queue } = withQueue(false, { more: [send("sending", "s1")] });
    const list = await tonightList();
    await within(list).findByRole("link", { name: "Re-queue Bambu" });
    queue.items = [send("error", "s1")];
    await act(() => vi.advanceTimersByTimeAsync(30_000));
    expect(await within(list).findByRole("button", { name: "Re-queue Bambu" })).toBeTruthy();
  });

  it("still re-queues when the printer's other prints and sends came before the failure", async () => {
    const before = "2026-11-01T10:00:00.000Z";
    const { posts } = withQueue(true, {
      later: [
        newer("verified", {
          created_at: before,
          completed_at: before,
          applied_at: "2026-11-06T12:00:00.000Z",
        }),
      ],
      more: [unitless({ updated_at: before }), unitless({ id: "s8", printer_id: "p-bed" })],
    });
    const list = await tonightList();
    fireEvent.click(await within(list).findByRole("button", { name: "Re-queue Bambu" }));
    await screen.findByText(/re-queued on Bambu/);
    expect(posts).toHaveLength(1);
  });

  it("shows why Re-queue is off and ties the reason to the button", async () => {
    const { posts } = withQueue(true, { versioned: false });
    const list = await tonightList();
    const button = await within(list).findByRole("button", { name: "Re-queue Bambu" });
    expect(button.getAttribute("aria-disabled")).toBe("true");
    const why = document.getElementById(button.getAttribute("aria-describedby")!);
    expect(why?.textContent).toBe(
      "Re-queue is off: The core did not report the queue version. Reload the queue.",
    );
    expect(why?.classList.contains("pp-visually-hidden")).toBe(false);
    fireEvent.click(button);
    fireEvent.keyDown(button, { key: "q" });
    expect(posts).toEqual([]);
    expect((await wcag(screen.getByRole("region", { name: "Tonight" }))).violations).toEqual([]);
  });

  it("re-queues once for a held Q", async () => {
    const { posts } = withQueue(true);
    const list = await tonightList();
    const button = await within(list).findByRole("button", { name: "Re-queue Bambu" });
    fireEvent.keyDown(button, { key: "q", repeat: true });
    await act(async () => {});
    expect(posts).toEqual([]);
    fireEvent.keyDown(button, { key: "q" });
    fireEvent.keyDown(button, { key: "q", repeat: true });
    await screen.findByText(/re-queued on Bambu/);
    expect(posts).toHaveLength(1);
  });
});
