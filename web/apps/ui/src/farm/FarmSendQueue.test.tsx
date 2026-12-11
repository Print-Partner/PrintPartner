import type { FarmPrinterList, Health, ProfileSummary, SendQueue } from "@print-partner/rust-client";
import { QueryClient } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import axe from "axe-core";
import { createMemoryRouter } from "react-router";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App } from "../App";
import { routes } from "../routes";

const QUEUE = "/api/v2/printer-send-queue";
const BUILDS = "/api/v2/plans";
const json = (body: unknown, status = 200) => Response.json(body, { status });

const health = (farm: "on" | "off"): Health => ({
  ok: true,
  authenticated: true,
  authentication_required: true,
  capabilities: [],
  multi_user: false,
  registration_open: false,
  modules: [
    farm === "on"
      ? { module: "farm", state: "on" }
      : { module: "farm", state: "off", reason: "turned_off" },
  ],
});

const summary = (id: number, name: string): ProfileSummary => ({
  id,
  name,
  order_number: null,
  special_request: null,
  part_count: 0,
  accepted_progress: { kind: "empty" },
  build_stale: false,
  freshness: {
    status: "untracked",
    accepted_at: null,
    accepted_input_set_id: null,
    reasons: [{ kind: "no_accepted_inputs" }],
  },
  archived_at: null,
  last_used_at: null,
  customer: null,
  due_date: null,
});
const profiles = [summary(2, "Synthetic spindle"), summary(5, "Synthetic bracket")];
const printers: FarmPrinterList["printers"] = ["Micron", "Trident"].map((name, i) => ({
  id: `p${i + 1}`,
  name,
  model: "Synthetic model",
  integration: null,
  state: { execution: "idle", bed_clear: "clear", display: "ready" },
  reason: null,
  last_heard_at: null,
  progress_percent: null,
  loaded_filaments: [],
}));
type Item = SendQueue["items"][number];
const queued: Item = {
  id: "queued",
  filename: "spindle.gcode",
  state: "queued",
  profile_id: 2,
  printer_id: "p1",
  start: false,
  wait_for_idle: false,
  unit_count: 0,
  created_at: null,
  updated_at: null,
  error: null,
  upload_job_id: null,
  outcome_unknown: false,
};
const unknown: Item = {
  ...queued,
  id: "unknown",
  profile_id: 5,
  filename: "bracket.gcode",
  printer_id: "p2",
  state: "error",
  outcome_unknown: true,
  upload_job_id: "job-unknown",
};
const removed: Item = { ...queued, id: "removed", filename: "removed.gcode", state: "cancelled" };

function renderFarm({
  farm = "on",
  queue = () => json({ items: [queued, unknown, removed] }),
  builds = () => json({ profiles }),
  layers = () => json({}, 404),
}: {
  farm?: "on" | "off";
  queue?: () => Response;
  builds?: () => Response;
  layers?: (build: number) => Response;
} = {}) {
  const fetchMock = vi.fn(async (path: string, init?: RequestInit) => {
    if (init?.method && init.method !== "GET") return json({}, 405);
    if (path === "/health") return json(health(farm));
    if (path === "/api/v2/printers") return json({ printers });
    if (path === QUEUE) return queue();
    if (path === BUILDS) return builds();
    if (path === `${BUILDS}/5`) return json(profiles[1]);
    const layerPath = /^\/api\/v2\/plans\/(\d+)\/layers$/.exec(path);
    if (layerPath) return layers(Number(layerPath[1]));
    return json({}, 404);
  });
  vi.stubGlobal("fetch", fetchMock);
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false, retryDelay: 0 } },
  });
  const router = createMemoryRouter(routes, { initialEntries: ["/farm"] });
  render(<App router={router} queryClient={queryClient} />);
  return {
    paths: () => fetchMock.mock.calls.map(([path]) => path),
    expectReadOnly: () => {
      expect(fetchMock.mock.calls.map(([, init]) => init?.method ?? "GET").every((m) => m === "GET"))
        .toBe(true);
      expect(queryClient.getMutationCache().getAll()).toEqual([]);
    },
  };
}

const queueSection = () => screen.getByRole("region", { name: "Send queue" });
const printerTable = () => screen.getByRole("table", { name: "Printers" });

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

it("shows sends from two Builds with matching printer names, states and Production links", async () => {
  const { paths, expectReadOnly } = renderFarm();
  const queue = within(await screen.findByRole("grid", { name: "Send queue" }));
  const first = await queue.findByRole("row", { name: /Synthetic spindle/ });
  const second = queue.getByRole("row", { name: /Synthetic bracket/ });
  expect(within(first).getAllByRole("cell").map((cell) => cell.textContent)).toEqual([
    "", "spindle.gcode", "Micron", "Not sent", "Move upMove downMove to top",
  ]);
  // A send that is not queued cannot be selected or reordered; an ended one can be re-queued.
  expect(within(second).getAllByRole("cell").map((cell) => cell.textContent)).toEqual([
    "", "bracket.gcode", "Trident", "Outcome unknown", "Re-queue",
  ]);
  expect(within(first).getByRole("link").getAttribute("href")).toBe("/builds/2/production");
  const production = within(second).getByRole("link", { name: "Open Production for Synthetic bracket" });
  expect(production.getAttribute("href")).toBe("/builds/5/production");
  expect(queue.queryByText("removed.gcode")).toBeNull();
  // Besides filter menus and details, only the queued send's reorder buttons and the ended
  // send's Re-queue, which are off until the core reports the queue version; nothing here
  // sends a print.
  expect(within(queueSection()).getAllByRole("button").map((b) => b.getAttribute("aria-haspopup")))
    .toEqual(["menu", "menu", "menu", "menu", "dialog", null, null, null, "dialog", null]);
  expect(within(printerTable()).getAllByText("Ready")).toHaveLength(2);
  expect(paths().filter((path) => path === QUEUE)).toHaveLength(1);
  expectReadOnly();

  fireEvent.click(production);
  const sends = within(await screen.findByRole("table", { name: "Sends" }));
  expect(sends.getByText("bracket.gcode")).toBeTruthy();
  expect(sends.queryByText("spindle.gcode")).toBeNull();
  expectReadOnly();
});

it("shows an empty queue independently of printer status", async () => {
  const { paths, expectReadOnly } = renderFarm({ queue: () => json({ items: [removed] }) });
  expect(await screen.findByText("No sends in the queue.")).toBeTruthy();
  expect(within(printerTable()).getAllByText("Ready")).toHaveLength(2);
  expect(paths()).not.toContain(BUILDS);
  expectReadOnly();
});

it("keeps printer status visible when the queue GET fails and can retry it", async () => {
  let fail = true;
  const queue = vi.fn(() =>
    fail ? json({ title: "Send queue is unavailable." }, 503) : json({ items: [] }),
  );
  const { paths, expectReadOnly } = renderFarm({ queue });
  const section = within(await screen.findByRole("region", { name: "Send queue" }));
  expect((await section.findByRole("alert")).textContent).toContain("Could not load Send queue.");
  expect(within(printerTable()).getAllByText("Ready")).toHaveLength(2);
  const before = paths().filter((path) => path === QUEUE).length;
  expect(before).toBe(4);
  fail = false;
  fireEvent.click(section.getByRole("button", { name: "Retry" }));
  expect(await section.findByText("No sends in the queue.")).toBeTruthy();
  expect(paths().filter((path) => path === QUEUE)).toHaveLength(before + 1);
  expectReadOnly();
});

it("shows IDs if lookup fails and leaves an unassigned send without a Production link", async () => {
  const { expectReadOnly } = renderFarm({
    builds: () => json({ title: "Builds unavailable" }, 503),
    queue: () => json({
      items: [queued, { ...queued, id: "unassigned", profile_id: null, printer_id: "old-printer" }],
    }),
  });
  const queue = within(await screen.findByRole("grid", { name: "Send queue", busy: false }));
  expect(queue.getByRole("link", { name: "Open Production for Build #2" }).getAttribute("href"))
    .toBe("/builds/2/production");
  const unassigned = within(queue.getByRole("row", { name: /No Build/ }));
  expect(unassigned.getByText("old-printer")).toBeTruthy();
  expect(unassigned.queryByRole("link")).toBeNull();
  expectReadOnly();
});

it("does not read or show the queue when the Farm Module is off", async () => {
  const { paths, expectReadOnly } = renderFarm({ farm: "off" });
  expect(await screen.findByText("The Farm module is off.")).toBeTruthy();
  expect(screen.queryByRole("region", { name: "Send queue" })).toBeNull();
  expect(paths()).not.toContain(QUEUE);
  expect(paths()).not.toContain(BUILDS);
  expectReadOnly();
});

describe("Queue filters", () => {
  const withOrder = (id: number, name: string, order: string | null) => ({
    ...summary(id, name),
    order_number: order,
  });
  const filterProfiles = [
    withOrder(2, "Synthetic spindle", "100231"),
    withOrder(5, "Synthetic bracket", null),
    // A leading number in a Build name is not an order number.
    withOrder(7, "100999 Synthetic panel", null),
    withOrder(9, "Synthetic hinge", "  100500 "),
  ];
  const base = (id: number, name: string) => ({
    layers: [
      { id: 1, layer_order: 0, layer_type: "base", project_id: id, project_name: name },
      { id: 2, layer_order: 1, layer_type: "addon", project_id: 99, project_name: "Synthetic addon" },
    ],
  });
  const kitLayers: Record<number, unknown> = {
    2: base(11, "Synthetic V kit"),
    5: base(12, "Synthetic T kit"),
    7: base(11, "Synthetic V kit"),
    9: { layers: [{ id: 3, layer_order: 0, layer_type: "base", project_id: null, project_name: null }] },
  };
  const send = (id: string, build: number | null, printer: string): Item => ({
    ...queued,
    id,
    filename: `${id}.gcode`,
    profile_id: build,
    printer_id: printer,
  });
  const items = [
    send("a", 2, "p1"),
    send("b", 2, "p2"),
    send("c", 5, "p1"),
    send("d", 7, "p2"),
    send("e", 9, "p1"),
    send("f", null, "p2"),
  ];
  const renderFilters = () =>
    renderFarm({
      queue: () => json({ items }),
      builds: () => json({ profiles: filterProfiles }),
      layers: (build) => json({ profile_id: build, ...(kitLayers[build] as object) }),
    });
  const section = () => within(queueSection());
  const menuButton = (name: string) => section().getByRole("button", { name: new RegExp(`^${name}`) });
  const files = () =>
    within(section().getByRole("grid", { name: "Send queue" }))
      .getAllByRole("row")
      .slice(1)
      .map((row) => within(row).getAllByRole("cell")[1]?.textContent);
  const filterRow = () => within(section().getByRole("group", { name: "Queue filters" }));
  const status = () => filterRow().getByRole("status");
  async function pick(filter: string, item: RegExp) {
    fireEvent.click(menuButton(filter));
    const menu = within(await section().findByRole("menu", { name: filter }));
    fireEvent.click(await menu.findByRole("menuitemradio", { name: item }));
  }

  it("narrows by kit from each Build's base layer, shows the count and a clearable chip", async () => {
    const { paths, expectReadOnly } = renderFilters();
    await screen.findByRole("row", { name: /Synthetic hinge/ });
    expect(section().getByText("6 plates")).toBeTruthy();
    expect(paths().some((path) => path.endsWith("/layers"))).toBe(false);

    const kit = menuButton("Kit");
    expect(kit.tagName).toBe("BUTTON");
    expect(kit.getAttribute("aria-haspopup")).toBe("menu");
    expect(section().queryByRole("combobox")).toBeNull();
    fireEvent.click(kit);
    const menu = within(await section().findByRole("menu", { name: "Kit" }));
    expect((await menu.findAllByRole("menuitemradio")).map((item) => item.textContent)).toEqual([
      "All kits",
      "Synthetic T kit (1)",
      "Synthetic V kit (3)",
      "No kit (2)",
    ]);
    fireEvent.click(menu.getByRole("menuitemradio", { name: "Synthetic V kit (3)" }));

    expect(files()).toEqual(["a.gcode", "b.gcode", "d.gcode"]);
    expect(section().getByText("3 of 6 plates")).toBeTruthy();
    expect(status().textContent).toBe("Filter kit Synthetic V kit. 3 of 6 plates.");
    const chips = within(section().getByRole("list", { name: "Active filters" }));
    fireEvent.click(chips.getByRole("button", { name: "Clear Kit: Synthetic V kit" }));
    expect(files()).toHaveLength(6);
    expect(document.activeElement).toBe(menuButton("Kit"));
    expect(status().textContent).toBe("Cleared kit filter. 6 plates.");
    expectReadOnly();
  });

  it("lists orders from the order field only and groups the rest under No order", async () => {
    const { expectReadOnly } = renderFilters();
    await screen.findByRole("row", { name: /Synthetic hinge/ });
    fireEvent.click(menuButton("Order"));
    const menu = within(await section().findByRole("menu", { name: "Order" }));
    expect(menu.getAllByRole("menuitemradio").map((item) => item.textContent)).toEqual([
      "All orders",
      "100231 (2)",
      "100500 (1)",
      "No order (3)",
    ]);
    fireEvent.click(menu.getByRole("menuitemradio", { name: "No order (3)" }));
    expect(files()).toEqual(["c.gcode", "d.gcode", "f.gcode"]);
    expect(section().getByText("3 of 6 plates")).toBeTruthy();
    expectReadOnly();
  });

  it("combines kit with Build and printer, shows every chip, and Clear filters resets", async () => {
    const { expectReadOnly } = renderFilters();
    await screen.findByRole("row", { name: /Synthetic hinge/ });
    await pick("Kit", /^Synthetic V kit/);
    await pick("Printer", /^Trident/);
    expect(files()).toEqual(["b.gcode", "d.gcode"]);
    await pick("Build", /^Synthetic spindle/);
    expect(files()).toEqual(["b.gcode"]);
    expect(section().getByText("1 of 6 plates")).toBeTruthy();
    const chips = within(section().getByRole("list", { name: "Active filters" }));
    expect(chips.getAllByRole("listitem").map((chip) => chip.firstChild?.textContent)).toEqual([
      "Build: Synthetic spindle",
      "Printer: Trident",
      "Kit: Synthetic V kit",
      "Clear filters",
    ]);
    fireEvent.click(chips.getByRole("button", { name: "Clear filters" }));
    expect(files()).toHaveLength(6);
    expect(section().queryByRole("list", { name: "Active filters" })).toBeNull();
    expect(document.activeElement).toBe(menuButton("Build"));
    expect(status().textContent).toBe("Cleared filters. 6 plates.");
    expectReadOnly();
  });

  it("changes a filter from the keyboard, announces it once, and passes axe with the menu open", async () => {
    const { expectReadOnly } = renderFilters();
    await screen.findByRole("row", { name: /Synthetic hinge/ });
    const printer = menuButton("Printer");
    printer.focus();
    fireEvent.keyDown(printer, { key: "ArrowDown" });
    const menu = await section().findByRole("menu", { name: "Printer" });
    await waitFor(() => expect(document.activeElement?.textContent).toBe("All printers"));
    expect(printer.getAttribute("aria-expanded")).toBe("true");

    const results = await axe.run(document.body, {
      runOnly: { type: "tag", values: ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22a", "wcag22aa"] },
      rules: { "color-contrast": { enabled: false } },
    });
    expect(results.violations).toEqual([]);

    fireEvent.keyDown(menu, { key: "ArrowDown" });
    fireEvent.keyDown(menu, { key: "ArrowDown" });
    expect(document.activeElement?.textContent).toBe("Trident (3)");
    fireEvent.keyDown(menu, { key: "Enter" });
    expect(section().queryByRole("menu")).toBeNull();
    expect(document.activeElement).toBe(printer);
    expect(files()).toEqual(["b.gcode", "d.gcode", "f.gcode"]);
    expect(filterRow().getAllByRole("status")).toHaveLength(1);
    expect(status().getAttribute("aria-live")).toBe("polite");
    expect(status().textContent).toBe("Filter printer Trident. 3 of 6 plates.");

    fireEvent.keyDown(printer, { key: "ArrowDown" });
    const again = await section().findByRole("menu", { name: "Printer" });
    await waitFor(() => expect(document.activeElement?.textContent).toBe("Trident (3)"));
    fireEvent.keyDown(again, { key: "Escape" });
    expect(section().queryByRole("menu")).toBeNull();
    expect(document.activeElement).toBe(printer);
    expect(status().textContent).toBe("Filter printer Trident. 3 of 6 plates.");
    expectReadOnly();
  });
});
