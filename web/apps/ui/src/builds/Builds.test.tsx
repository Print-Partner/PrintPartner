import type { Health, ProfileSummary } from "@print-partner/rust-client";
import type { QueryClient } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { createMemoryRouter } from "react-router";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App, createQueryClient } from "../App";
import { OFFLINE_REASON } from "../frame/connection";
import { routes } from "../routes";
import { firstStlPath } from "../screen/sourceThumb";
import { firstSourceId } from "./buildThumb";
import { normalizeOrderNumber } from "./BuildsList";

const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });

const summary = (
  id: number,
  name: string,
  extra: Partial<ProfileSummary> = {},
): ProfileSummary => ({
  id,
  name,
  order_number: null,
  special_request: null,
  part_count: 4,
  accepted_progress: { kind: "ready", total_units: 40, remaining_units: 28 },
  build_stale: false,
  freshness: { status: "current", accepted_input_set_id: 1, accepted_at: "2026-10-02T00:05:00Z" },
  archived_at: null,
  last_used_at: "2026-10-03T12:00:00Z",
  customer: null,
  due_date: null,
  ...extra,
});

const BUILDS = [
  summary(2, "Synthetic Build 01", { order_number: "SO-1001", special_request: "Matte black" }),
  summary(5, "Synthetic Build 04", { accepted_progress: { kind: "empty" } }),
  summary(9, "Synthetic Build 08", {
    accepted_progress: { kind: "unavailable", reason: "uninitialized" },
    archived_at: "2026-10-20T00:00:00Z",
  }),
];

const health = (orders: "on" | "off"): Health => ({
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
  modules:
    orders === "on"
      ? [{ module: "orders", state: "on" }]
      : [{ module: "orders", state: "off", reason: "default_off" }],
});

const action = (planId: number, kind: string, label: string, reason: string) => ({
  kind,
  label,
  reason,
  stage_id: "checkoff",
  target: { plan_id: planId, tab: "checkoff", draft_id: null },
  draft_id: null,
  issue_count: null,
  item_count: null,
  unit_count: null,
});

// The feed ranks Build 5 first, unlike the list's order, so a test can tell they differ.
const TASKS = {
  tasks: [
    {
      plan_id: 5,
      build_name: "Synthetic Build 04",
      due_date: null,
      attention: false,
      rank_reason: "No Sources",
      next_action: action(5, "attach_sources", "Attach Sources", "This Build has no Sources"),
    },
    {
      plan_id: 2,
      build_name: "Synthetic Build 01",
      due_date: null,
      attention: true,
      rank_reason: "Prints await verification",
      next_action: action(
        2,
        "verify_prints",
        "Verify prints",
        "2 prints are waiting for verification",
      ),
    },
  ],
  unavailable: [
    {
      plan_id: 9,
      build_name: "Synthetic Build 08",
      reason: "Accepted Plan failed its integrity check",
    },
  ],
};

const stage = (id: string, taskCount?: number) => ({
  id,
  group: id === "sources" || id === "plan" ? "prepare" : "make",
  label: id,
  status: {
    kind: taskCount ? "needs_attention" : "ready",
    summary: "",
    task_count: taskCount ?? null,
    active_count: null,
  },
});

const workflow = (id: number) => ({
  build: { id, name: "Synthetic Build 01" },
  sources: { kind: "ready", attached_count: 2 },
  accepted_plan: {
    kind: "ready",
    plan_version: 1,
    revision_id: 1,
    total_units: 40,
    remaining_units: 28,
  },
  working_plan: { kind: "none" },
  stock: { kind: "not_ready" },
  stages: [stage("sources"), stage("plan", 1), stage("production"), stage("checkoff", 2)],
  next_action: TASKS.tasks[1].next_action,
  active_work: {
    awaiting_verification: 2,
    failed_jobs: 0,
    failed_verifications: 0,
    printing_jobs: 0,
    queued_jobs: 0,
    remaining_units: 28,
    sending_jobs: 0,
    total_units: 40,
  },
});

type Handler = (path: string) => Response | Promise<Response>;

type FetchMock = ReturnType<typeof vi.fn<(path: string) => Promise<Response>>> & {
  settled: () => Promise<void>;
};

/** A fake core: /health with the Orders module as given, plus `handler` for the rest. */
function core(handler: Handler, orders: "on" | "off" = "on"): FetchMock {
  const pending = new Set<Promise<unknown>>();
  const fn = vi.fn((path: string) => {
    const request = Promise.resolve(path === "/health" ? json(health(orders)) : handler(path));
    const tracked = request.then(
      () => undefined,
      () => undefined,
    );
    pending.add(tracked);
    void tracked.finally(() => pending.delete(tracked));
    return request;
  });
  return Object.assign(fn, {
    async settled() {
      while (pending.size > 0) {
        await Promise.all([...pending]);
      }
    },
  });
}

const BUILDS_QUERIES = [
  ["core", "health"],
  ["core", "modules"],
  ["core", "builds"],
  ["core", "tasks"],
] as const;

function isQuerySettled(
  queryClient: QueryClient,
  key: readonly unknown[],
  allowError: boolean,
): boolean {
  const state = queryClient.getQueryState(key);
  if (!state || state.fetchStatus !== "idle") return false;
  return state.status === "success" || (allowError && state.status === "error");
}

function findSettledQueryError(
  queryClient: QueryClient,
  keys: readonly (readonly unknown[])[],
): Error | undefined {
  for (const key of keys) {
    const state = queryClient.getQueryState(key);
    if (state?.status === "error" && state.fetchStatus === "idle") {
      return state.error instanceof Error
        ? state.error
        : new Error(`Query ${JSON.stringify(key)} failed`);
    }
  }
  return undefined;
}

async function waitForQueries(
  queryClient: QueryClient,
  keys: readonly (readonly unknown[])[],
  fetchMock?: Partial<FetchMock>,
  allowError = false,
) {
  const ready = () =>
    queryClient.isFetching() === 0 &&
    keys.every((key) => isQuerySettled(queryClient, key, allowError));

  if (!ready()) {
    await new Promise<void>((resolve, reject) => {
      let unsubscribe = () => {};
      const check = () => {
        const error = allowError ? undefined : findSettledQueryError(queryClient, keys);
        if (error) {
          unsubscribe();
          reject(error);
          return;
        }
        if (ready()) {
          unsubscribe();
          resolve();
        }
      };
      unsubscribe = queryClient.getQueryCache().subscribe(check);
      check();
    });
  }
  await fetchMock?.settled?.();
}

async function waitForBuildsLoaded(
  queryClient: QueryClient,
  fetchMock?: Partial<FetchMock>,
  empty = false,
) {
  await waitForQueries(
    queryClient,
    empty ? [["core", "health"], ["core", "modules"], ["core", "builds"]] : BUILDS_QUERIES,
    fetchMock,
  );
  await act(async () => {
    await new Promise<void>((resolve) => setTimeout(resolve, 0));
  });
  const modules = queryClient.getQueryData<Health>(["core", "modules"]);
  const ordersOn =
    modules?.modules?.some((m) => m.module === "orders" && m.state === "on") ?? false;
  await waitFor(
    () => {
      expect(document.querySelector('[data-status="online"]')).not.toBeNull();
      if (empty) {
        expect(
          screen.getByText("No Builds yet. Press Create Build to start one from a Library Source."),
        ).toBeTruthy();
        return;
      }
      expect(screen.queryByText("Loading next actions.")).toBeNull();
      const buildsTable = screen.getByRole("table", { name: "Builds" });
      if (ordersOn) {
        expect(within(buildsTable).getByRole("columnheader", { name: "Order" })).toBeTruthy();
      } else {
        expect(screen.getByText("The Orders module is off.")).toBeTruthy();
      }
    },
    { timeout: 8_000 },
  );
}

const plans: Handler = (path) => {
  if (path === "/api/v2/plans") return json({ profiles: BUILDS });
  if (path === "/api/v2/tasks") return json(TASKS);
  const flow = /^\/api\/v2\/plans\/(\d+)\/workflow$/.exec(path);
  if (flow) return json(workflow(Number(flow[1])));
  // The Filament section's cases are in Filament.test.tsx.
  if (path.endsWith("/filament-shortfalls")) {
    return json({ kind: "module_off", module: "spoolman", reason: "default_off" });
  }
  const match = /^\/api\/v2\/plans\/(\d+)(\/layers)?$/.exec(path);
  const build = BUILDS.find((b) => b.id === Number(match?.[1]));
  if (!build)
    return json(
      { type: "urn:print-partner:problem:not-found", title: "Not Found", status: 404 },
      404,
    );
  if (!match?.[2]) return json(build);
  return json({
    profile_id: build.id,
    layers: [
      {
        id: 12,
        layer_order: 1,
        layer_type: "addon",
        project_id: 7,
        project_name: "Synthetic Source 02",
      },
      {
        id: 11,
        layer_order: 0,
        layer_type: "base",
        project_id: 4,
        project_name: "Synthetic Source 05",
      },
    ],
  });
};

function renderAt(path: string, fetchImpl: ReturnType<typeof core>) {
  vi.stubGlobal("fetch", fetchImpl);
  const router = createMemoryRouter(routes, { initialEntries: [path] });
  const queryClient = createQueryClient();
  // Keep the app's retry counts, without the backoff between attempts.
  queryClient.setDefaultOptions({
    queries: { ...queryClient.getDefaultOptions().queries, retryDelay: 0 },
  });
  render(<App router={router} queryClient={queryClient} />);
  return { router, queryClient };
}

const table = () => screen.getByRole("table", { name: "Builds" });
const requested = (fetchMock: ReturnType<typeof core>) => fetchMock.mock.calls.map(([p]) => p);

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe("UI7-03 and UI7-04 due dates and duplicate orders", () => {
  const DATED = [
    summary(1, "Undated", { order_number: "SO-7" }),
    summary(2, "Due later", { due_date: "2026-11-20" }),
    // The same order as "Undated" once normalized, as the core compares them.
    summary(3, "Late", { order_number: " so-7 ", due_date: "2026-11-10" }),
    summary(4, "Late but printed", {
      due_date: "2026-11-01",
      accepted_progress: { kind: "ready", total_units: 4, remaining_units: 0 },
    }),
    summary(5, "Late but archived", {
      order_number: "SO-7",
      due_date: "2026-11-02",
      archived_at: "2026-11-03T00:00:00Z",
    }),
    summary(6, "Blank order", { order_number: " " }),
    summary(7, "Also blank", { order_number: "" }),
  ];
  const dated: Handler = (path) =>
    path === "/api/v2/plans"
      ? json({ profiles: DATED })
      : path === "/api/v2/tasks"
        ? json({ tasks: [], unavailable: [] })
        : plans(path);
  const names = () =>
    within(table())
      .getAllByRole("row")
      .slice(1)
      .map((row) => row.querySelector("th a")!.textContent);

  it("sorts by due date, earliest first and none last, and filters overdue and undated Builds", async () => {
    vi.useFakeTimers({ toFake: ["Date"], now: new Date(2026, 10, 15, 12) });
    const fetchMock = core(dated);
    const { queryClient } = renderAt("/builds", fetchMock);
    await waitForBuildsLoaded(queryClient, fetchMock);
    await screen.findByRole("link", { name: "Late" });
    expect(names()).toEqual([
      "Late but printed",
      "Late but archived",
      "Late",
      "Due later",
      "Undated",
      "Blank order",
      "Also blank",
    ]);
    const show = screen.getByRole("radiogroup", { name: "Show Builds" });
    fireEvent.click(within(show).getByRole("radio", { name: "Overdue (1)" }));
    expect(names()).toEqual(["Late"]);
    expect(within(table()).getByText("Overdue")).toBeTruthy();
    fireEvent.click(within(show).getByRole("radio", { name: "No due date (3)" }));
    expect(names()).toEqual(["Undated", "Blank order", "Also blank"]);
    fireEvent.click(within(show).getByRole("radio", { name: "All (7)" }));
    expect(names()).toHaveLength(7);
  });

  it("moves Overdue past midnight while the list stays open", async () => {
    vi.useFakeTimers({
      toFake: ["Date", "setInterval", "clearInterval"],
      now: new Date(2026, 10, 20, 23, 59),
    });
    const fetchMock = core(dated);
    const { queryClient } = renderAt("/builds", fetchMock);
    await waitForBuildsLoaded(queryClient, fetchMock);
    await screen.findByRole("link", { name: "Late" });
    const show = screen.getByRole("radiogroup", { name: "Show Builds" });
    expect(within(show).getByRole("radio", { name: "Overdue (1)" })).toBeTruthy();
    act(() => vi.advanceTimersByTime(2 * 60_000));
    expect(within(show).getByRole("radio", { name: "Overdue (2)" })).toBeTruthy();
  });

  it("lists Builds that share an order number each on its own row, marked, not merged", async () => {
    const fetchMock = core(dated);
    const { queryClient } = renderAt("/builds", fetchMock);
    await waitForBuildsLoaded(queryClient, fetchMock);
    await screen.findByRole("link", { name: "Late" });
    const row = (name: string) => screen.getByRole("link", { name }).closest("tr")!;
    expect(within(row("Undated")).getByText("Duplicate order")).toBeTruthy();
    expect(within(row("Undated")).getByText("Also on Late")).toBeTruthy();
    expect(within(row("Late")).getByText("Also on Undated")).toBeTruthy();
    expect(within(row("Due later")).queryByText("Duplicate order")).toBeNull();
    expect(within(row("Late")).queryByText(/Late but archived/)).toBeNull();
    expect(within(row("Late but archived")).queryByText("Duplicate order")).toBeNull();
    expect(within(row("Blank order")).queryByText("Duplicate order")).toBeNull();
    expect(within(row("Also blank")).queryByText("Duplicate order")).toBeNull();
    // A filter that hides one of the pair still says the order is shared.
    fireEvent.click(screen.getByRole("radio", { name: /No due date/ }));
    expect(within(row("Undated")).getByText("Also on Late")).toBeTruthy();
  });
  it("resets an empty overdue filter without changing stored Builds", async () => {
    vi.useFakeTimers({ toFake: ["Date"], now: new Date(2000, 0, 1, 12) });
    const fetchMock = core(dated);
    const { queryClient } = renderAt("/builds", fetchMock);
    await waitForBuildsLoaded(queryClient, fetchMock);
    await screen.findByRole("link", { name: "Late" });
    fireEvent.click(screen.getByRole("radio", { name: "Overdue (0)" }));
    expect(screen.getByText("No Builds match this filter.")).toBeTruthy();
    expect(screen.queryByRole("table", { name: "Builds" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Show all Builds" }));
    expect(names()).toHaveLength(7);
    expect(screen.getByRole("radio", { name: "All (7)" }).getAttribute("aria-checked")).toBe(
      "true",
    );
  });

  it("normalizes order numbers as order_authority::normalize does", () => {
    expect(normalizeOrderNumber("\uFEFF Po-7\u3000")).toBe("po-7");
    expect(normalizeOrderNumber("Order \u00A0\t 12")).toBe("order 12");
    expect(normalizeOrderNumber("#1001")).not.toBe(normalizeOrderNumber("1001"));
    expect(normalizeOrderNumber(" \u2028 ")).toBeNull();
    expect(normalizeOrderNumber(null)).toBeNull();
  });
});

describe("UI2-01 Builds list", () => {
  it("shows name, order, progress and next action from the Rust API, in the list's order", async () => {
    const fetchMock = core(plans);
    const { queryClient } = renderAt("/builds", fetchMock);
    await waitForBuildsLoaded(queryClient, fetchMock);
    await screen.findByRole("link", { name: "Synthetic Build 01" });
    await screen.findByRole("columnheader", { name: "Order" });
    await screen.findByText("Attach Sources");
    const rows = within(table()).getAllByRole("row");
    expect(rows.map((r) => [...r.querySelectorAll("th, td")].map((c) => c.textContent))).toEqual([
      ["Build", "Order", "Due", "Progress", "Next action"],
      ["Synthetic Build 01", "SO-1001", "None", "12 of 40 units printed", "Verify printsNeeds you"],
      ["Synthetic Build 04", "None", "None", "No accepted units", "Attach Sources"],
      [
        "Synthetic Build 08Archived",
        "None",
        "None",
        "Progress unavailable: not computed yet",
        "Not availableAccepted Plan failed its integrity check",
      ],
    ]);
    expect(requested(fetchMock)).toContain("/api/v2/tasks");
    expect(screen.getByRole("link", { name: "Synthetic Build 01" }).getAttribute("href")).toBe(
      "/builds/2",
    );
    expect(requested(fetchMock)).toContain("/api/v2/plans");
    expect(
      requested(fetchMock).every(
        (p) => p === "/health" || p === "/api/v2/tasks" || p.startsWith("/api/v2/plans"),
      ),
    ).toBe(true);
  });

  it("says a Build missing from the feed has nothing open", async () => {
    const fetchMock = core((p) =>
      p === "/api/v2/tasks" ? json({ ...TASKS, unavailable: [] }) : plans(p),
    );
    const { queryClient } = renderAt("/builds", fetchMock);
    await waitForBuildsLoaded(queryClient, fetchMock);
    await screen.findByText("Attach Sources");
    const row = screen.getByRole("link", { name: "Synthetic Build 08" }).closest("tr")!;
    expect(row.lastElementChild?.textContent).toBe("Nothing open");
  });

  it("keeps the Builds readable when next actions fail, and retries them", async () => {
    let tasksUp = false;
    const fetchMock = core((p) => (p === "/api/v2/tasks" && !tasksUp ? json({}, 503) : plans(p)));
    const { queryClient } = renderAt("/builds", fetchMock);
    await waitForQueries(queryClient, BUILDS_QUERIES, fetchMock, true);
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("Could not load next actions.");
    expect(screen.getAllByText("Not loaded")).toHaveLength(3);
    expect(screen.getByRole("link", { name: "Synthetic Build 01" })).toBeTruthy();
    tasksUp = true;
    fireEvent.click(within(alert).getByRole("button", { name: "Retry" }));
    await waitForBuildsLoaded(queryClient, fetchMock);
    expect(await screen.findByText("Attach Sources")).toBeTruthy();
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("moves focus between Builds with Up, Down, Home and End", async () => {
    const fetchMock = core(plans);
    const { queryClient } = renderAt("/builds", fetchMock);
    await waitForBuildsLoaded(queryClient, fetchMock);
    const first = await screen.findByRole("link", { name: "Synthetic Build 01" });
    first.focus();
    const key = (k: string) => fireEvent.keyDown(document.activeElement!, { key: k });
    key("ArrowDown");
    expect(document.activeElement?.textContent).toBe("Synthetic Build 04");
    key("End");
    expect(document.activeElement?.textContent).toBe("Synthetic Build 08");
    key("ArrowDown");
    expect(document.activeElement?.textContent).toBe("Synthetic Build 08");
    key("Home");
    expect(document.activeElement).toBe(first);
    key("ArrowUp");
    expect(document.activeElement).toBe(first);
  });

  it("keeps the focused Build focused when the list refreshes", async () => {
    const fetchMock = core(plans);
    const { queryClient } = renderAt("/builds", fetchMock);
    await waitForBuildsLoaded(queryClient, fetchMock);
    const link = await screen.findByRole("link", { name: "Synthetic Build 04" });
    link.focus();
    await act(() => queryClient.refetchQueries({ queryKey: ["core", "builds"] }));
    expect(document.activeElement).toBe(link);
  });

  it("keeps the focused Build focused when a refresh fails", async () => {
    let fail = false;
    const fetchMock = core((p) => (fail ? json({}, 500) : plans(p)));
    const { queryClient } = renderAt("/builds", fetchMock);
    await waitForBuildsLoaded(queryClient, fetchMock);
    const link = await screen.findByRole("link", { name: "Synthetic Build 04" });
    link.focus();
    fail = true;
    await act(() => queryClient.refetchQueries({ queryKey: ["core", "builds"] }).catch(() => {}));
    await screen.findByText(/Could not refresh Builds/);
    expect(link.isConnected).toBe(true);
    expect(document.activeElement).toBe(link);
  });
});

describe("UI2-03 Builds list states", () => {
  it("loading shows no rows and no numbers", () => {
    renderAt(
      "/builds",
      core(() => new Promise<Response>(() => {})),
    );
    const section = screen.getByRole("heading", { level: 1, name: "Builds" }).closest("section")!;
    expect(section.dataset.state).toBe("loading");
    expect(section.textContent).not.toMatch(/\d/);
  });

  it("empty says so and names Create Build", async () => {
    const fetchMock = core(() => json({ profiles: [] }));
    const { queryClient } = renderAt("/builds", fetchMock);
    await waitForBuildsLoaded(queryClient, fetchMock, true);
    expect(
      await screen.findByText(
        "No Builds yet. Press Create Build to start one from a Library Source.",
      ),
    ).toBeTruthy();
    expect(screen.getByRole("button", { name: "Create Build" })).toBeTruthy();
    expect(screen.getByRole("list", { name: "Your first Build" })).toBeTruthy();
  });

  it("error with nothing loaded offers Retry and recovers", async () => {
    let fail = true;
    renderAt(
      "/builds",
      core((p) => (fail ? json({}, 503) : plans(p))),
    );
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("Could not load Builds.");
    expect(alert.textContent).toContain("Rust core answered 503 for /api/v2/plans");
    fail = false;
    fireEvent.click(within(alert).getByRole("button", { name: "Retry" }));
    expect(await screen.findByRole("link", { name: "Synthetic Build 01" })).toBeTruthy();
  });

  it("error keeps the last-known Builds with their time", async () => {
    let fail = false;
    const fetchMock = core((p) => (fail ? json({}, 500) : plans(p)));
    const { queryClient } = renderAt("/builds", fetchMock);
    await waitForBuildsLoaded(queryClient, fetchMock);
    await screen.findByRole("link", { name: "Synthetic Build 01" });
    fail = true;
    await act(() => queryClient.refetchQueries({ queryKey: ["core", "builds"] }).catch(() => {}));
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("Could not refresh Builds. Showing data from");
    expect(alert.querySelector("time")).toBeTruthy();
    expect(screen.getByRole("link", { name: "Synthetic Build 01" })).toBeTruthy();
  });

  it("an answer that breaks the contract is an error, not a partly drawn list", async () => {
    renderAt(
      "/builds",
      core(() => json({ profiles: [{ id: "2", name: 5 }] })),
    );
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("does not match the client contract");
    expect(screen.queryByRole("table")).toBeNull();
  });

  it("Orders module off hides order numbers and says how to show them", async () => {
    const fetchMock = core(plans, "off");
    const { queryClient } = renderAt("/builds", fetchMock);
    await waitForBuildsLoaded(queryClient, fetchMock);
    await screen.findByText("The Orders module is off.");
    expect(
      screen.getByText(
        "When it is on, this list shows each Build's order number and due date, sorted by due date.",
      ),
    ).toBeTruthy();
    expect(screen.queryByRole("radiogroup", { name: "Show Builds" })).toBeNull();
    expect(screen.getByRole("link", { name: "See Modules in Settings" }).getAttribute("href")).toBe(
      "/settings#modules",
    );
    expect(within(table()).queryByRole("columnheader", { name: "Order" })).toBeNull();
    expect(screen.queryByText("SO-1001")).toBeNull();
  });

  it("shows order numbers once a failed Module read recovers", async () => {
    let healthUp = false;
    const fetchMock = vi.fn((path: string) =>
      Promise.resolve(
        path === "/health" ? (healthUp ? json(health("on")) : json({}, 503)) : plans(path),
      ),
    );
    vi.useFakeTimers({ shouldAdvanceTime: true });
    renderAt("/builds", fetchMock as unknown as ReturnType<typeof core>);
    await screen.findByRole("link", { name: "Synthetic Build 01" });
    await act(() => vi.advanceTimersByTimeAsync(1_000));
    expect(within(table()).queryByRole("columnheader", { name: "Order" })).toBeNull();
    healthUp = true;
    await act(() => vi.advanceTimersByTimeAsync(6_000));
    expect(await within(table()).findByRole("columnheader", { name: "Order" })).toBeTruthy();
    expect(screen.getByText("SO-1001")).toBeTruthy();
  });

  it("offline keeps the loaded Builds readable and says why", async () => {
    let down = false;
    const fetchMock = vi.fn((path: string) => {
      if (down) return Promise.reject(new TypeError("Failed to fetch"));
      return Promise.resolve(path === "/health" ? json(health("on")) : plans(path));
    });
    vi.useFakeTimers({ shouldAdvanceTime: true });
    renderAt("/builds", fetchMock as unknown as ReturnType<typeof core>);
    const link = await screen.findByRole("link", { name: "Synthetic Build 01" });
    link.focus();
    down = true;
    await act(() => vi.advanceTimersByTimeAsync(31_000));
    await waitFor(() => expect(screen.getByText("Offline")).toBeTruthy());
    const section = screen.getByRole("heading", { level: 1, name: "Builds" }).closest("section")!;
    expect(section.dataset.state).toBe("offline");
    expect(within(section).getByRole("status").textContent).toContain(OFFLINE_REASON);
    expect(screen.getByRole("link", { name: "Synthetic Build 01" })).toBe(link);
    expect(document.activeElement).toBe(link);
  });
});

describe("UI2-02 Build Overview", () => {
  it("opens from the list with the seven tabs including Machine", async () => {
    const { router } = renderAt("/builds", core(plans));
    fireEvent.click(await screen.findByRole("link", { name: "Synthetic Build 01" }));
    expect(router.state.location.pathname).toBe("/builds/2");
    await screen.findByRole("heading", { level: 1, name: "Synthetic Build 01" });
    const tabs = within(screen.getByRole("navigation", { name: "Build sections" })).getAllByRole(
      "link",
    );
    expect(tabs.map((t) => t.textContent)).toEqual([
      "Overview",
      "Sources",
      "Plan",
      "Production",
      "Checkoff",
      "Machine",
      "History",
    ]);
    expect(tabs[0].getAttribute("aria-current")).toBe("page");
  });

  it("shows progress, Plan state, order fields and layers in layer order", async () => {
    renderAt("/builds/2", core(plans));
    await screen.findByText("Order", { selector: "dt" });
    const fact = (term: string) =>
      screen.getByText(term, { selector: "dt" }).nextElementSibling?.textContent;
    expect(fact("Progress")).toBe("12 of 40 units printed");
    expect(fact("Parts")).toBe("4");
    expect(fact("Plan")).toMatch(/^Current, accepted /);
    expect(fact("Order")).toBe("SO-1001");
    expect(fact("Customer request")).toBe("Matte black");
    await screen.findByText("Open decisions", { selector: "dt" });
    expect(fact("Next action")).toBe("Verify prints2 prints are waiting for verification");
    expect(fact("Open decisions")).toBe("3");
    const layers = within(screen.getByRole("list", { name: "Layers" }));
    expect(layers.getAllByRole("listitem").map((l) => l.textContent)).toEqual([
      "Synthetic Source 05 base",
      "Synthetic Source 02 addon",
    ]);
  });

  it("says when the Build's workflow could not load, with a Retry", async () => {
    renderAt(
      "/builds/2",
      core((p) => (p.endsWith("/workflow") ? json({}, 500) : plans(p))),
    );
    await screen.findByText(/Could not load: Rust core answered 500/);
    expect(screen.getByRole("button", { name: "Retry" })).toBeTruthy();
    expect(screen.getByRole("heading", { level: 2, name: "Layers" })).toBeTruthy();
  });

  it("says when the Build's workflow could not refresh, keeping its time and a Retry", async () => {
    let fail = false;
    const { queryClient } = renderAt(
      "/builds/2",
      core((p) => (fail && p.endsWith("/workflow") ? json({}, 500) : plans(p))),
    );
    await screen.findByText("Open decisions", { selector: "dt" });
    fail = true;
    await act(() =>
      queryClient.refetchQueries({ queryKey: ["core", "workflow", 2] }).catch(() => {}),
    );
    const detail = (await screen.findByText(/Could not refresh: Rust core answered 500/)).closest(
      "span",
    )!;
    expect(detail.querySelector("time")).toBeTruthy();
    expect(screen.getByText("Verify prints")).toBeTruthy();
    fail = false;
    fireEvent.click(within(detail).getByRole("button", { name: "Retry" }));
    await waitFor(() => expect(screen.queryByText(/Could not refresh/)).toBeNull());
  });

  it("lists stale reasons in words", async () => {
    const stale = summary(2, "Synthetic Build 01", {
      freshness: {
        status: "stale",
        accepted_input_set_id: 3,
        accepted_at: "2026-10-02T00:05:00Z",
        reasons: [
          {
            kind: "source_revision_changed",
            accepted_revision_id: 1,
            current_revision_id: 2,
            source_id: 4,
            source_name: "Synthetic Source 05",
          },
        ],
        untracked_sources: [],
      },
    });
    renderAt(
      "/builds/2",
      core((p) => (p === "/api/v2/plans/2" ? json(stale) : plans(p))),
    );
    expect(
      await screen.findByText("Synthetic Source 05 has a newer revision than the accepted Plan"),
    ).toBeTruthy();
  });

  it("Orders module off hides the order fields on the Overview", async () => {
    renderAt("/builds/2", core(plans, "off"));
    await screen.findByText(
      "When it is on, the Overview shows this Build's order number and customer request.",
    );
    expect(screen.queryByText("SO-1001")).toBeNull();
    expect(screen.queryByText("Matte black")).toBeNull();
  });

  it("a Build the core does not have is Not found", async () => {
    renderAt("/builds/4", core(plans));
    expect(await screen.findByRole("heading", { level: 1, name: "Not found" })).toBeTruthy();
  });

  it.each(["/builds/0", "/builds/abc", "/builds/9007199254740993"])(
    "%s is Not found without a request",
    (path) => {
      const fetchMock = core(plans);
      renderAt(path, fetchMock);
      expect(screen.getByRole("heading", { level: 1, name: "Not found" })).toBeTruthy();
      expect(requested(fetchMock).filter((p) => p.startsWith("/api"))).toEqual([]);
    },
  );

  it("an error keeps the last-known Overview with a Retry", async () => {
    let fail = false;
    const { queryClient } = renderAt(
      "/builds/2",
      core((p) => (fail ? json({}, 503) : plans(p))),
    );
    await screen.findByRole("heading", { level: 2, name: "Layers" });
    fail = true;
    await act(() => queryClient.refetchQueries({ queryKey: ["core", "build", 2] }).catch(() => {}));
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("Could not refresh Synthetic Build 01.");
    expect(within(alert).getByRole("button", { name: "Retry" })).toBeTruthy();
    expect(screen.getByRole("heading", { level: 2, name: "Layers" })).toBeTruthy();
  });

  it("the Production tab replaces its placeholder and keeps the tab bar", async () => {
    renderAt("/builds/2/production", core(plans));
    expect(screen.getByRole("heading", { level: 1, name: "Production" })).toBeTruthy();
    expect(screen.queryByText(/This tab arrives in a later slice/)).toBeNull();
    const tabs = within(screen.getByRole("navigation", { name: "Build sections" })).getAllByRole(
      "link",
    );
    expect(tabs.find((t) => t.getAttribute("aria-current") === "page")?.textContent).toBe(
      "Production",
    );
  });
});

interface RecordedObserver {
  callback: IntersectionObserverCallback;
}

const thumbObservers: RecordedObserver[] = [];

function installBuildViewport() {
  thumbObservers.length = 0;
  vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function rect(
    this: HTMLElement,
  ) {
    const top = this.dataset.build === "9" ? 5000 : 8;
    return {
      x: 0,
      y: top,
      top,
      left: 0,
      right: 40,
      bottom: top + 40,
      width: 40,
      height: 40,
      toJSON() {
        return {};
      },
    } as DOMRect;
  });
  vi.stubGlobal(
    "IntersectionObserver",
    class {
      constructor(callback: IntersectionObserverCallback) {
        this.callback = callback;
        thumbObservers.push(this);
      }
      callback: IntersectionObserverCallback;
      observe() {}
      unobserve() {}
      disconnect() {}
      takeRecords() {
        return [];
      }
      root = null;
      rootMargin = "";
      thresholds = [];
    },
  );
}

const SOURCE_FILES = {
  source_id: 4,
  revision_id: 44,
  files: [
    { path: "readme.md", kind: "document", size_bytes: 20 },
    { path: "stl/box.stl", kind: "stl", size_bytes: 2048 },
  ],
};

describe("Build list Source thumbnails", () => {
  it("uses the lowest layer's first STL, and waits to read a row below the fold", async () => {
    installBuildViewport();
    const fetchMock = core((path) => {
      if (path === "/api/v1/sources/4/files") return json(SOURCE_FILES);
      return plans(path);
    });
    renderAt("/builds", fetchMock);
    const image = await waitFor(() => {
      const found = document.querySelector('img[src*="/api/v1/sources/4/thumbnail?path=stl%2Fbox.stl"]');
      if (!found) throw new Error("thumbnail not requested");
      return found;
    });
    expect(image.getAttribute("src")).toBe("/api/v1/sources/4/thumbnail?path=stl%2Fbox.stl");
    const calls = requested(fetchMock);
    expect(calls).toContain("/api/v2/plans/2/layers");
    expect(calls).toContain("/api/v1/sources/4/files");
    expect(calls).not.toContain("/api/v2/plans/9/layers");
    expect(calls.some((path) => String(path).includes("/sources/7/"))).toBe(false);
    const observer = thumbObservers[0];
    if (!observer) throw new Error("below-fold row did not observe");
    const target = document.querySelector('[data-build="9"]');
    if (!target) throw new Error("below-fold row has no box");
    observer.callback(
      [{ isIntersecting: true, target } as IntersectionObserverEntry],
      observer as unknown as IntersectionObserver,
    );
    await waitFor(() => expect(requested(fetchMock)).toContain("/api/v2/plans/9/layers"));
  });

  it("shows a placeholder when the thumbnail fails", async () => {
    installBuildViewport();
    const fetchMock = core((path) => {
      if (path === "/api/v1/sources/4/files") return json(SOURCE_FILES);
      return plans(path);
    });
    renderAt("/builds", fetchMock);
    await waitFor(() => {
      if (!document.querySelector('[data-path="stl/box.stl"] img')) {
        throw new Error("thumbnail not requested");
      }
    });
    for (const image of document.querySelectorAll('[data-path="stl/box.stl"] img')) {
      fireEvent.error(image);
    }
    expect(screen.getAllByRole("img", { name: "No thumbnail" }).length).toBeGreaterThan(0);
    expect(document.querySelector('[data-path="stl/box.stl"] img')).toBeNull();
  });

  it("shows a placeholder when the Build has no Source, and does not ask for a thumbnail", async () => {
    installBuildViewport();
    const fetchMock = core((path) => {
      if (path.endsWith("/layers")) {
        return json({
          profile_id: 2,
          layers: [
            { id: 1, layer_order: 0, layer_type: "base", project_id: null, project_name: null },
          ],
        });
      }
      return plans(path);
    });
    renderAt("/builds", fetchMock);
    await waitFor(() =>
      expect(screen.getAllByRole("img", { name: "No thumbnail" })).toHaveLength(2),
    );
    expect(requested(fetchMock).some((path) => String(path).includes("/sources/"))).toBe(false);
  });

  it("picks the lowest layer and the first STL in the file list", () => {
    expect(
      firstSourceId([
        { layer_order: 2, project_id: 7 },
        { layer_order: 0, project_id: null },
        { layer_order: 1, project_id: 4 },
      ]),
    ).toBe(4);
    expect(firstSourceId([{ layer_order: 0, project_id: null }])).toBeNull();
    expect(
      firstStlPath([
        { path: "readme.md", kind: "document" },
        { path: "b.stl", kind: "stl" },
        { path: "a.stl", kind: "stl" },
      ]),
    ).toBe("b.stl");
    expect(firstStlPath([{ path: "readme.md", kind: "document" }])).toBeNull();
  });
});
