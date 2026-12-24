import type {
  BuildHistoryPage,
  DraftAcceptPreview,
  DraftWorkspace,
  Health,
} from "@print-partner/rust-client";
import { focusManager, onlineManager } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { createMemoryRouter } from "react-router";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App, createQueryClient } from "../App";
import { overviewOf } from "../core/overview.test-utils";
import { routes } from "../routes";
import { HISTORY_EMPTY } from "./planCopy";

const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });

const health = (farm: "on" | "off"): Health => ({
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
    farm === "on"
      ? [{ module: "farm", state: "on" }]
      : [{ module: "farm", state: "off", reason: "default_off" }],
});

type Handler = (path: string, init?: RequestInit) => Response | Promise<Response>;

/** A fake core: /health with the Farm module as given, plus `handler` for the rest. */
function core(handler: Handler, farm: "on" | "off" = "on") {
  return vi.fn((path: string, init?: RequestInit) =>
    Promise.resolve(path === "/health" ? json(health(farm)) : handler(path, init)),
  );
}

function renderAt(path: string, fetchImpl: ReturnType<typeof core>) {
  vi.stubGlobal("fetch", fetchImpl);
  const router = createMemoryRouter(routes, { initialEntries: [path] });
  const queryClient = createQueryClient();
  queryClient.setDefaultOptions({
    queries: { ...queryClient.getDefaultOptions().queries, retryDelay: 0 },
    mutations: { ...queryClient.getDefaultOptions().mutations, retryDelay: 0 },
  });
  render(<App router={router} queryClient={queryClient} />);
  return { router, queryClient };
}

/** Typed text keeps the page open when the session ends. */
const typeSomewhere = () => {
  const box = document.body.appendChild(document.createElement("textarea"));
  fireEvent.input(box, { target: { value: "note" } });
  box.remove();
};

const requested = (fetchMock: ReturnType<typeof core>) => fetchMock.mock.calls.map(([p]) => p);

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

type Entry = BuildHistoryPage["entries"][number];

const entry = (
  type: Entry["type"],
  id: string,
  minute: number,
  summary: string,
  extra: Partial<Entry> = {},
): Entry => ({
  id: `${type}:${id}`,
  type,
  at: `2026-11-05T10:${String(minute).padStart(2, "0")}:00.000Z`,
  actor: "user",
  summary,
  link: { kind: type, id },
  ...extra,
});

// One read returns every kind, newest first, and a cursor to one older page.
const FIRST: BuildHistoryPage = {
  plan_id: 2,
  entries: [
    entry("decision", "4", 50, "Use PETG for the brackets", { actor: "assistant" }),
    entry("checkoff_burst", "9", 40, "3 units checked off", {
      undo: { undoable: false, reason: "no_undo_token" },
    }),
    entry("send", "q-1", 30, "Sent plate 1 to Voron 2.4", {
      undo: { undoable: false, reason: "printer_command" },
    }),
    entry("snapshot", "2", 20, "Before accepting revision 2"),
    entry("revision", "2", 10, "Accepted revision 2"),
  ],
  next_cursor: "older-1",
};
const OLDER: BuildHistoryPage = {
  plan_id: 2,
  entries: [entry("revision", "1", 1, "Accepted revision 1")],
  next_cursor: null,
};

const history: Handler = (path) => {
  if (path === "/api/v2/plans/2/history") return json(FIRST);
  if (path === "/api/v2/plans/2/history?cursor=older-1") return json(OLDER);
  return json({ title: "Not Found", status: 404 }, 404);
};

const table = () => screen.getByRole("table", { name: "History" });
const rows = () =>
  within(table())
    .getAllByRole("row")
    .slice(1)
    .map((row) => row.querySelector("th")!.firstChild!.textContent);
const row = (summary: string) => screen.getByText(summary).closest("tr")!;

describe("UI8-01 History lists the Build's records from one read", () => {
  it("shows revisions, snapshots, bursts, sends and decisions, newest first", async () => {
    const fetchMock = core(history);
    renderAt("/builds/2/history", fetchMock);
    await screen.findByText("Use PETG for the brackets");
    expect(rows()).toEqual(["Decision", "Checkoff burst", "Send", "Snapshot", "Accepted revision"]);
    expect(within(row("Use PETG for the brackets")).getByText("Assistant")).toBeTruthy();
    expect(within(row("Accepted revision 2")).getByText("You")).toBeTruthy();
    expect(requested(fetchMock).filter((p) => p.includes("/history"))).toEqual([
      "/api/v2/plans/2/history",
    ]);
    const tabs = within(screen.getByRole("navigation", { name: "Build sections" })).getAllByRole(
      "link",
    );
    expect(tabs.find((t) => t.getAttribute("aria-current") === "page")?.textContent).toBe(
      "History",
    );
  });

  it("loads older entries from the page's cursor", async () => {
    const fetchMock = core(history);
    renderAt("/builds/2/history", fetchMock);
    fireEvent.click(await screen.findByRole("button", { name: "Show older entries" }));
    await screen.findByText("Accepted revision 1");
    expect(rows()).toHaveLength(6);
    expect(requested(fetchMock)).toContain("/api/v2/plans/2/history?cursor=older-1");
    expect(screen.queryByRole("button", { name: "Show older entries" })).toBeNull();
    expect(document.activeElement).toBe(row("Accepted revision 1"));
  });

  it("keeps the loaded entries when an older page fails, and retries that page", async () => {
    let olderUp = false;
    const fetchMock = core((path) =>
      path.includes("cursor=") && !olderUp ? json({}, 503) : history(path),
    );
    renderAt("/builds/2/history", fetchMock);
    fireEvent.click(await screen.findByRole("button", { name: "Show older entries" }));
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("Could not load older entries.");
    expect(screen.queryByText(/Could not refresh/)).toBeNull();
    expect(rows()).toHaveLength(5);
    expect(document.activeElement).toBe(within(alert).getByRole("button", { name: "Retry" }));
    olderUp = true;
    fireEvent.click(within(alert).getByRole("button", { name: "Retry" }));
    await screen.findByText("Accepted revision 1");
    expect(rows()).toHaveLength(6);
    expect(requested(fetchMock).filter((p) => p === "/api/v2/plans/2/history")).toHaveLength(1);
  });

  it("loads older entries after a refresh that is still running, not instead of it", async () => {
    let refresh: (() => void) | undefined;
    const fetchMock = core(history);
    const { queryClient } = renderAt("/builds/2/history", fetchMock);
    const button = await screen.findByRole("button", { name: "Show older entries" });
    fetchMock.mockImplementation((path) => {
      if (path !== "/api/v2/plans/2/history") return core(history)(path);
      const accepted = entry("revision", "3", 9, "Accepted revision 3");
      const page = { ...FIRST, entries: [accepted, ...FIRST.entries] };
      return new Promise((done) => (refresh = () => done(json(page))));
    });
    act(() => void queryClient.invalidateQueries({ queryKey: ["core", "history", 2] }));
    await waitFor(() => expect(refresh).toBeTruthy());
    fireEvent.click(button);
    refresh!();
    await screen.findByText("Accepted revision 1");
    expect(rows()).toHaveLength(7);
    expect(screen.getByText("Accepted revision 3")).toBeTruthy();
    await waitFor(() => expect(document.activeElement).toBe(row("Accepted revision 1")));
    expect(requested(fetchMock).filter((path) => path.includes("cursor="))).toHaveLength(1);
  });

  it("lets a refresh finish that began too late for the screen to show it", async () => {
    let refresh: (() => void) | undefined;
    const fetchMock = core(history);
    const { queryClient } = renderAt("/builds/2/history", fetchMock);
    const button = await screen.findByRole("button", { name: "Show older entries" });
    fetchMock.mockImplementation((path) => {
      if (path !== "/api/v2/plans/2/history") return core(history)(path);
      const accepted = entry("revision", "3", 9, "Accepted revision 3");
      const page = { ...FIRST, entries: [accepted, ...FIRST.entries] };
      return new Promise((done) => (refresh = () => done(json(page))));
    });
    act(() => {
      void queryClient.invalidateQueries({ queryKey: ["core", "history", 2] });
      button.click();
    });
    await waitFor(() => expect(refresh).toBeTruthy());
    expect(requested(fetchMock).some((path) => path.includes("cursor="))).toBe(false);
    refresh!();
    await screen.findByText("Accepted revision 1");
    expect(screen.getByText("Accepted revision 3")).toBeTruthy();
    expect(rows()).toHaveLength(7);
  });

  /** History with a refresh under way that never answers, or whose every try fails until `heal`. */
  const refreshing = async (first: () => Promise<Response>) => {
    let healed = false;
    let olderPage: BuildHistoryPage | null = OLDER;
    const accepted = entry("revision", "3", 9, "Accepted revision 3");
    const fetchMock = core(history);
    const { queryClient } = renderAt("/builds/2/history", fetchMock);
    const button = await screen.findByRole("button", { name: "Show older entries" });
    fetchMock.mockImplementation((path) => {
      if (path.includes("cursor=")) {
        return Promise.resolve(olderPage ? json(olderPage) : json({}, 502));
      }
      if (path !== "/api/v2/plans/2/history") return core(history)(path);
      if (!healed) return first();
      return Promise.resolve(json({ ...FIRST, entries: [accepted, ...FIRST.entries] }));
    });
    const reads = () => requested(fetchMock).filter((path) => path.endsWith("/history")).length;
    act(() => void queryClient.invalidateQueries({ queryKey: ["core", "history", 2] }));
    await waitFor(() => expect(reads()).toBeGreaterThan(1));
    const older = () => requested(fetchMock).filter((path) => path.includes("cursor="));
    const empty = () => (olderPage = { ...OLDER, entries: [] });
    const lose = () => (olderPage = null);
    return { button, older, empty, lose, heal: () => (healed = true) };
  };

  it("loads older entries when a refresh hangs, and then refreshes again", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const { button, older, heal } = await refreshing(() => new Promise(() => {}));
    fireEvent.click(button);
    await screen.findByRole("button", { name: "Loading older entries" });
    await act(() => vi.advanceTimersByTimeAsync(4_000));
    expect(older()).toHaveLength(0);
    heal();
    await act(() => vi.advanceTimersByTimeAsync(1_500));
    expect(await screen.findByText("Accepted revision 1")).toBeTruthy();
    expect(await screen.findByText("Accepted revision 3")).toBeTruthy();
    expect(rows()).toHaveLength(7);
    expect(document.activeElement).toBe(row("Accepted revision 1"));
  });

  it("refreshes again after an older page that has nothing left in it", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const { button, heal, empty } = await refreshing(() => new Promise(() => {}));
    empty();
    fireEvent.click(button);
    heal();
    await act(() => vi.advanceTimersByTimeAsync(5_500));
    expect(await screen.findByText("Accepted revision 3")).toBeTruthy();
    expect(rows()).toHaveLength(6);
    expect(document.activeElement).toBe(row("Accepted revision 2"));
  });

  it("still says that a refresh failed after older entries were loaded", async () => {
    const { button } = await refreshing(() => Promise.resolve(json({}, 503)));
    await screen.findByText(/Could not refresh/);
    fireEvent.click(button);
    await screen.findByText("Accepted revision 1");
    await waitFor(() => expect(screen.getByText(/Could not refresh/)).toBeTruthy());
    expect(rows()).toHaveLength(6);
    expect(document.activeElement).toBe(row("Accepted revision 1"));
  });

  it("still says that a refresh failed when older entries fail to load after it", async () => {
    const { button, lose, heal } = await refreshing(() => Promise.resolve(json({}, 503)));
    const outOfDate = async () => {
      const banner = (await screen.findByText(/Could not refresh/)).closest<HTMLElement>(
        ".pp-banner",
      );
      expect(banner!.textContent).toContain("503");
      return banner!;
    };
    await outOfDate();
    lose();
    fireEvent.click(button);
    const failed = await screen.findByText("Could not load older entries.");
    expect(failed.closest(".pp-banner")!.textContent).toContain("502");
    expect(rows()).toHaveLength(5);
    heal();
    fireEvent.click(within(await outOfDate()).getByRole("button", { name: "Retry" }));
    await screen.findByText("Accepted revision 3");
    expect(screen.queryByText(/Could not/)).toBeNull();
    expect(screen.getByRole("button", { name: "Show older entries" })).toBeTruthy();
  });

  it("shows Not found for a missing Build and does not retry it", async () => {
    const fetchMock = core(() =>
      json({ title: "Not Found", status: 404, detail: "Profile not found" }, 404),
    );
    renderAt("/builds/999/history", fetchMock);
    expect(await screen.findByRole("heading", { name: "Not found" })).toBeTruthy();
    expect(screen.queryByText(/Could not load/)).toBeNull();
    expect(requested(fetchMock).filter((p) => p === "/api/v2/plans/999/history")).toHaveLength(1);
  });

  it("says when nothing has happened yet", async () => {
    renderAt(
      "/builds/2/history",
      core(() => json({ plan_id: 2, entries: [], next_cursor: null })),
    );
    expect(await screen.findByText(HISTORY_EMPTY)).toBeTruthy();
    expect(screen.getByRole("link", { name: "Open Plan" }).getAttribute("href")).toBe(
      "/builds/2/plan",
    );
    expect(HISTORY_EMPTY).toMatch(/^Nothing has happened to this Build yet\./);
    expect(HISTORY_EMPTY).toMatch(/snapshots Accept saves/);
  });
});

describe("UI8-03 History says which entries cannot be undone and why", () => {
  it("shows a send and an old burst as not undoable with the reason, and offers no Undo", async () => {
    renderAt("/builds/2/history", core(history));
    await screen.findByText("Sent plate 1 to Voron 2.4");
    const send = row("Sent plate 1 to Voron 2.4");
    expect(send.lastElementChild!.textContent).toBe(
      "Not undoableA printer command cannot be undone",
    );
    expect(row("3 units checked off").lastElementChild!.textContent).toBe(
      "Not undoableNo undo is kept for this burst",
    );
    expect(row("Accepted revision 2").lastElementChild!.textContent).toBe("");
    expect(screen.queryByRole("button", { name: "Undo" })).toBeNull();
  });
});

type Undo = NonNullable<Entry["undo"]>;
const refusedUndo = (reason: NonNullable<Undo["reason"]>, detail = "Refused"): Undo => ({
  undoable: false,
  reason,
  detail,
});
const SCOPE = "Undo reverses the whole burst: 2 beds on Builds 2 and 5";
const BURST = entry("checkoff_burst", "job-a", 45, "Checked off 2 units", {
  undo: { undoable: true, scope: SCOPE },
});
const UNDO_PATH = "/api/v2/plans/2/history/checkoff_burst%3Ajob-a/undo";
const BURSTS: BuildHistoryPage = {
  plan_id: 2,
  entries: [
    BURST,
    entry("checkoff_burst", "manual-b", 44, "Unchecked 1 unit", {
      undo: refusedUndo("state_changed", "Checkoff changed since this burst"),
    }),
    entry("checkoff_burst", "manual-c", 43, "Assembled 1 unit", {
      undo: refusedUndo("already_undone"),
    }),
    entry("checkoff_burst", "job-1", 42, "Checked off 1 unit from plate.gcode", {
      undo: refusedUndo("archived"),
    }),
    entry("send", "q-1", 30, "Sent plate 1 to Voron 2.4", { undo: refusedUndo("printer_command") }),
  ],
  next_cursor: null,
};

/** History with one undoable burst. `undoAnswer` answers each undo POST and calls `land`
 * when the core applied that undo; History then lists the burst as already undone. */
function undoable(
  undoAnswer: (land: () => void) => Response = (land) => {
    land();
    return json({ undone_at: "2026-11-05T11:00:00.000Z", entry: null });
  },
) {
  let undone = false;
  return core((path, init) => {
    if (path === UNDO_PATH && init?.method === "POST") {
      return undoAnswer(() => {
        undone = true;
      });
    }
    if (path !== "/api/v2/plans/2/history") return json({ title: "Not Found", status: 404 }, 404);
    if (!undone) return json(BURSTS);
    const done = { ...BURST, undo: refusedUndo("already_undone") };
    return json({ ...BURSTS, entries: [done, ...BURSTS.entries.slice(1)] });
  });
}

const undoCell = (summary: string) => row(summary).lastElementChild!.textContent;

describe("UI8-03 Undo of a checkoff burst works from History", () => {
  it("offers Undo only where the core allows it and says why elsewhere", async () => {
    renderAt("/builds/2/history", undoable());
    await screen.findByText("Checked off 2 units");
    expect(within(row("Checked off 2 units")).getByRole("button", { name: "Undo" })).toBeTruthy();
    expect(undoCell("Checked off 2 units")).toBe(`Undo${SCOPE}`);
    expect(screen.getAllByRole("button", { name: "Undo" })).toHaveLength(1);
    expect(undoCell("Unchecked 1 unit")).toBe(
      "Not undoableCheckoff changed sinceCheckoff changed since this burst",
    );
    expect(undoCell("Assembled 1 unit")).toBe("Not undoableAlready undone");
    expect(undoCell("Checked off 1 unit from plate.gcode")).toBe(
      "Not undoableA Build it touched is archived",
    );
    expect(undoCell("Sent plate 1 to Voron 2.4")).toBe(
      "Not undoableA printer command cannot be undone",
    );
  });

  it("undoes a burst with a bodyless POST and reloads every core read", async () => {
    const fetchMock = undoable();
    const { queryClient } = renderAt("/builds/2/history", fetchMock);
    const invalidate = vi.spyOn(queryClient, "invalidateQueries");
    await screen.findByText("Checked off 2 units");
    fireEvent.click(screen.getByRole("button", { name: "Undo" }));
    const status = await screen.findByText("Undid the checkoff burst: Checked off 2 units.");
    expect(status.getAttribute("role")).toBe("status");
    expect(document.activeElement).toBe(status.parentElement);
    const post = fetchMock.mock.calls.find(([, init]) => init?.method === "POST")!;
    expect(post[0]).toBe(UNDO_PATH);
    expect(post[1]!.body).toBeUndefined();
    await waitFor(() => expect(undoCell("Checked off 2 units")).toBe("Not undoableAlready undone"));
    expect(invalidate.mock.calls.map(([filters]) => filters?.queryKey)).toEqual([["core"]]);
  });

  it("says why a refused undo failed", async () => {
    const detail = "Checkoff changed since this burst: a later change on its Parts depends on it";
    renderAt(
      "/builds/2/history",
      undoable(() => json({ title: "Conflict", status: 409, detail }, 409)),
    );
    await screen.findByText("Checked off 2 units");
    fireEvent.click(screen.getByRole("button", { name: "Undo" }));
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("Could not undo the checkoff burst.");
    expect(alert.textContent).toContain(detail);
  });

  it("sends one undo however often Undo is clicked while it is in flight", async () => {
    const fetchMock = undoable();
    renderAt("/builds/2/history", fetchMock);
    await screen.findByText("Checked off 2 units");
    const button = screen.getByRole("button", { name: "Undo" });
    fireEvent.click(button);
    fireEvent.click(button);
    await screen.findByText("Undid the checkoff burst: Checked off 2 units.");
    expect(fetchMock.mock.calls.filter(([, init]) => init?.method === "POST")).toHaveLength(1);
  });

  it.each([
    [409, "This Checkoff burst was already undone"],
    // A printer burst's undo deletes its entry.
    [404, "History entry not found"],
  ])(
    "counts an undo whose answer was lost as done when the resend answers %i %s",
    async (code, detail) => {
      let sends = 0;
      const fetchMock = undoable((land) => {
        sends += 1;
        // The first send lands, but its answer is lost on the way back.
        if (sends === 1) {
          land();
          throw new TypeError("Failed to fetch");
        }
        return json({ title: "Refused", status: code, detail }, code);
      });
      renderAt("/builds/2/history", fetchMock);
      await screen.findByText("Checked off 2 units");
      fireEvent.click(screen.getByRole("button", { name: "Undo" }));
      await screen.findByText("Undid the checkoff burst: Checked off 2 units.");
      expect(screen.queryByRole("alert")).toBeNull();
      expect(sends).toBe(2);
      await waitFor(() =>
        expect(undoCell("Checked off 2 units")).toBe("Not undoableAlready undone"),
      );
    },
  );

  it("does not say that History was reloaded when the session ended before it was", async () => {
    let ended = false;
    let tries = 0;
    const inner = undoable();
    const fetchMock = vi.fn(async (path: string, init?: RequestInit) => {
      if (ended) return json({ title: "Unauthorized", status: 401 }, 401);
      if (path === UNDO_PATH) {
        tries += 1;
        // The last try is lost too, and the session ends before anything can be read again.
        ended = tries === 3;
        throw new TypeError("Failed to fetch");
      }
      return inner(path, init);
    });
    renderAt("/builds/2/history", fetchMock as unknown as typeof inner);
    await screen.findByText("Checked off 2 units");
    typeSomewhere();
    fireEvent.click(screen.getByRole("button", { name: "Undo" }));
    const said = await screen.findByText(/^The undo of the checkoff burst may not have reached/);
    await screen.findByText(/^You were signed out\./);
    expect(said.textContent).toBe(
      "The undo of the checkoff burst may not have reached the core. After you sign in, check whether it was undone.",
    );
  });

  it("says an undo may not have reached the core when every send is lost", async () => {
    renderAt(
      "/builds/2/history",
      undoable(() => {
        throw new TypeError("Failed to fetch");
      }),
    );
    await screen.findByText("Checked off 2 units");
    fireEvent.click(screen.getByRole("button", { name: "Undo" }));
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain(
      "The undo of the checkoff burst may not have reached the core. History was reloaded",
    );
    expect(alert.textContent).not.toContain("Could not undo");
    expect(document.activeElement).toBe(alert.parentElement);
  });
});

// Restore as draft: Build 2 at accepted revision 4, with one restorable snapshot and one the
// old app saved.
const DIGEST = "a".repeat(64);
const BASE = { revision_id: 4, plan_version: 3 };
const BUILD = { name: "Bracket kit", order_number: null, customer: null, due_date: null };
const OPEN = {
  draft_id: 9,
  state: "open",
  lifecycle_version: 2,
  snapshot_digest: DIGEST,
  base: BASE,
};
const RESTORED = { ...OPEN, draft_id: 12, lifecycle_version: 1 };
const RESTORE_PATH = "/api/v2/plans/2/snapshots/7/restore";

const SNAPSHOTS: BuildHistoryPage = {
  plan_id: 2,
  entries: [
    entry("snapshot", "7", 30, "Snapshot before apply", { restorable: true }),
    entry("snapshot", "3", 20, "Before PETG", { restorable: false }),
    entry("revision", "4", 10, "Accepted revision 4"),
  ],
  next_cursor: null,
};

const restoredWorkspace = (draft: typeof OPEN): DraftWorkspace => ({
  profile_id: 2,
  draft,
  parts: [
    {
      draft_part_id: 31,
      base_revision_part_id: 11,
      part_key: "bracket.stl",
      filename: "bracket.stl",
      relative_path: "stl/bracket.stl",
      source_layer: "base:Kit",
      role: "primary",
      quantity_inferred: 2,
      quantity_override: null,
      quantity_effective: 2,
      included: true,
    },
  ],
  diff: { base_is_current: true, added: [], removed: [], changed: [] },
  reconciliation: { kind: "ready", reused_units: 2, new_units: 0, surplus_units: 0 },
});

const restoredPreview: DraftAcceptPreview = {
  kind: "changed",
  revision: {
    draft_id: 12,
    expected_snapshot_digest: DIGEST,
    expected_lifecycle_version: 1,
    expected_base: BASE,
    expected_header_version: null,
  },
  snapshot: {
    saved_before_accept: true,
    detail: "Print Partner saves a snapshot of the accepted Plan before it accepts this draft.",
  },
  changes: {
    fields: [
      {
        draft_part_id: 31,
        filename: "bracket.stl",
        field: "quantity_override",
        old: { kind: "integer", value: 4 },
        new: null,
      },
    ],
    header: [],
    inputs: [],
    parts_added: [],
    parts_removed: [],
    required_units: { added: [], removed: [], printed_affected: [] },
    plates: { cleared: [] },
    stock: { kind: "off" },
    duplicate_orders: [],
    production: null,
    blocked_by: [],
  },
};

/** `commit` restores the draft without an answer, as when that answer is lost. */
type Restore = (init: RequestInit, commit: () => void) => Response | Promise<Response>;

/**
 * A fake core for restore: History, the Plan reads, and `restore` for the restore POST.
 * The Plan shows the restored draft once a restore has answered 200.
 */
function restoreCore(restore: Restore, { open = false } = {}) {
  let restored = false;
  return core((path, init) => {
    if (path === RESTORE_PATH) {
      const commit = () => void (restored = true);
      return Promise.resolve(restore(init!, commit)).then((response) => {
        if (response.ok) commit();
        return response;
      });
    }
    if (path === "/api/v2/plans/2/history") return json(SNAPSHOTS);
    if (path === "/api/v2/plans/2/drafts/header") return json({ build: BUILD, base: BASE });
    if (path === "/api/v2/plans/2/drafts") {
      const drafts = restored ? [RESTORED] : open ? [OPEN] : [];
      return json({ profile_id: 2, drafts });
    }
    if (path === "/api/v2/plans/2/drafts/9") return json(restoredWorkspace(OPEN));
    if (path === "/api/v2/plans/2/drafts/9/header") {
      return json({ draft_id: 9, build: BUILD, draft: null });
    }
    if (path === "/api/v2/plans/2/drafts/12") return json(restoredWorkspace(RESTORED));
    if (path === "/api/v2/plans/2/drafts/12/header") {
      return json({ draft_id: 12, build: BUILD, draft: null });
    }
    if (path === "/api/v2/plans/2/drafts/12/accept-preview") return json(restoredPreview);
    return json({ title: "Not Found", status: 404 }, 404);
  });
}

const restored = () => json(restoredWorkspace(RESTORED));
const refused = (status: number, code: string) =>
  json({ type: "about:blank", title: "Conflict", status, code }, status);

const writes = (fetchMock: ReturnType<typeof core>) =>
  fetchMock.mock.calls
    .filter(([, init]) => init?.method && init.method !== "GET")
    .map(([path, init]) => ({
      path,
      key: new Headers(init!.headers).get("idempotency-key"),
      body: JSON.parse(String(init!.body)),
    }));

describe("UI8-02 R on a snapshot opens Restore as draft into the Accept gate", () => {
  it("R on a restorable snapshot restores it as a draft and opens Accept on that draft", async () => {
    const fetchMock = restoreCore(restored);
    const { router } = renderAt("/builds/2/plan", fetchMock);
    await screen.findByRole("button", { name: "Start a draft" });
    fireEvent.click(screen.getByRole("link", { name: "History" }));
    await screen.findByText("Snapshot before apply");
    fireEvent.keyDown(row("Snapshot before apply"), { key: "r" });
    const gate = await screen.findByRole("dialog", { name: "Accept this draft" });
    expect(router.state.location.pathname).toBe("/builds/2/plan");
    expect(gate.textContent).toContain(
      "This draft restores Snapshot before apply. Accepting publishes that Plan. Printed units and printer commands stay as they are.",
    );
    await within(gate).findByText("bracket.stl: Quantity 4 to none");
    expect(gate.contains(document.activeElement)).toBe(true);
    // The restore is the only write: nothing is accepted, and no printer is asked.
    const sent = writes(fetchMock);
    expect(sent).toEqual([
      {
        path: RESTORE_PATH,
        key: expect.any(String),
        body: { mode: "draft", expected_base: BASE, expected_draft: null },
      },
    ]);
    expect(requested(fetchMock)).toContain("/api/v2/plans/2/drafts/12/accept-preview");
  });

  it("restores at once while the browser reports no network, and nothing on reconnect", async () => {
    const fetchMock = restoreCore(restored, { open: true });
    const { router } = renderAt("/builds/2/plan", fetchMock);
    await screen.findByText("bracket.stl");
    try {
      onlineManager.setOnline(false);
      // The first visit: History itself loads from the core.
      fireEvent.click(screen.getByRole("link", { name: "History" }));
      await screen.findByText("Snapshot before apply");
      fireEvent.click(screen.getByRole("button", { name: "Restore as draft" }));
      await screen.findByRole("dialog", { name: "Accept this draft" });
      expect(router.state.location.pathname).toBe("/builds/2/plan");
    } finally {
      act(() => onlineManager.setOnline(true));
    }
    await act(() => new Promise((settled) => setTimeout(settled, 100)));
    expect(writes(fetchMock)).toHaveLength(1);
  });

  it.each([
    ["the network", () => onlineManager.setOnline(false)],
    ["the window", () => focusManager.setFocused(false)],
  ])(
    "ends a Restore whose read of the Plan failed, and sends nothing when %s is back (GRE-2544)",
    async (_, leave) => {
      let isDown = false;
      const inner = restoreCore(restored, { open: true });
      const fetchMock = vi.fn((path: string, init?: RequestInit) =>
        isDown && path.startsWith("/api/v2/plans/2/drafts")
          ? Promise.reject<Response>(new TypeError("Failed to fetch"))
          : inner(path, init),
      ) as unknown as typeof inner;
      renderAt("/builds/2/history", fetchMock);
      await screen.findByText("Snapshot before apply");
      isDown = true;
      leave();
      try {
        fireEvent.click(screen.getByRole("button", { name: "Restore as draft" }));
        await screen.findByText(/Could not read the Plan before restoring/);
        isDown = false;
      } finally {
        act(() => {
          onlineManager.setOnline(true);
          focusManager.setFocused(undefined);
        });
      }
      await act(() => new Promise((settled) => setTimeout(settled, 100)));
      expect(writes(fetchMock)).toEqual([]);
    },
  );

  it("names a refused edit of the Plan that Restore as draft replaces", async () => {
    const plan = restoreCore(restored, { open: true });
    const fetchMock = core((path, init) =>
      path === "/api/v2/plans/2/drafts/header" && init?.method === "PUT"
        ? json({ title: "Conflict", status: 409, code: "duplicate_order" }, 409)
        : plan(path, init),
    );
    renderAt("/builds/2/plan", fetchMock);
    const name = await screen.findByRole("textbox", { name: "Name" });
    fireEvent.change(name, { target: { value: "Bracket kit v2" } });
    fireEvent.keyDown(name, { key: "Enter" });
    await screen.findByText(/Not saved: Name: Bracket kit v2\./);
    fireEvent.click(screen.getByRole("link", { name: "History" }));
    await screen.findByText("Snapshot before apply");
    fireEvent.click(screen.getByRole("button", { name: "Restore as draft" }));
    const gate = await screen.findByRole("dialog", { name: "Accept this draft" });
    expect(within(gate).getByRole("alert").textContent).toContain("Name: Bracket kit v2");
    const notes = screen.getByRole("region", { name: "Unsaved edits", hidden: true });
    expect(notes.textContent).toContain("Name: Bracket kit v2");
  });

  it("refuses Restore until a header edit of the Plan is saved", async () => {
    let answer = (_: Response) => {};
    const plan = restoreCore(restored, { open: true });
    const fetchMock = core((path, init) =>
      path === "/api/v2/plans/2/drafts/header" && init?.method === "PUT"
        ? new Promise<Response>((resolve) => (answer = resolve))
        : plan(path, init),
    );
    renderAt("/builds/2/plan", fetchMock);
    const name = await screen.findByRole("textbox", { name: "Name" });
    fireEvent.change(name, { target: { value: "Bracket kit v2" } });
    fireEvent.keyDown(name, { key: "Enter" });
    await waitFor(() => expect(writes(fetchMock)).toHaveLength(1));
    fireEvent.click(screen.getByRole("link", { name: "History" }));
    await screen.findByText("Snapshot before apply");
    const restore = screen.getByRole("button", { name: "Restore as draft" });
    expect(document.getElementById(restore.getAttribute("aria-describedby")!)?.textContent).toBe(
      "Restore as draft is off until the Plan has saved your last edit.",
    );
    fireEvent.click(restore);
    fireEvent.keyDown(row("Snapshot before apply"), { key: "r" });
    answer(json({ title: "Conflict", status: 409, code: "stale_draft" }, 409));
    await waitFor(() => expect(restore.hasAttribute("aria-disabled")).toBe(false));
    // `R` is still held from before the core refused the edit, which only the Plan tab shows.
    fireEvent.keyDown(row("Snapshot before apply"), { key: "r", repeat: true });
    await act(() => new Promise((settled) => setTimeout(settled, 20)));
    expect(writes(fetchMock)).toHaveLength(1);
  });

  it("Restore as draft names the open draft it replaces", async () => {
    const fetchMock = restoreCore(restored, { open: true });
    renderAt("/builds/2/history", fetchMock);
    await screen.findByText("Snapshot before apply");
    fireEvent.click(
      within(row("Snapshot before apply")).getByRole("button", { name: "Restore as draft" }),
    );
    await screen.findByRole("dialog", { name: "Accept this draft" });
    expect(writes(fetchMock)[0]!.body).toEqual({
      mode: "draft",
      expected_base: BASE,
      expected_draft: OPEN,
    });
  });

  it("offers restore only on snapshots the core can restore", async () => {
    const fetchMock = restoreCore(restored);
    renderAt("/builds/2/history", fetchMock);
    await screen.findByText("Before PETG");
    expect(row("Before PETG").lastElementChild!.textContent).toBe(
      "Not restorableIt holds no accepted Plan of this Build",
    );
    expect(within(row("Accepted revision 4")).queryByRole("button")).toBeNull();
    expect(screen.getAllByRole("button", { name: "Restore as draft" })).toHaveLength(1);
    fireEvent.keyDown(row("Before PETG"), { key: "r" });
    fireEvent.keyDown(row("Accepted revision 4"), { key: "R" });
    fireEvent.keyDown(row("Snapshot before apply"), { key: "r", ctrlKey: true });
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(writes(fetchMock)).toEqual([]);
  });

  it.each([
    [
      409,
      "snapshot_not_restorable",
      "This snapshot holds no accepted Plan of this Build, so it cannot be restored.",
    ],
    [409, "inputs_changed", "The Build's Sources changed since this snapshot was saved"],
    [409, "printed_units_affected", "Restore never rewinds printed units."],
    [409, "base_changed", "The accepted Plan changed while restoring."],
    [409, "draft_changed", "The open draft changed while restoring."],
    [409, "accepted_baseline_required", "This Build has no accepted Plan yet"],
    [422, "required_unit_set_unavailable", "The accepted Plan has no Required units yet"],
    [422, "invalid_header", "saved in this snapshot is no longer valid"],
    [422, "build_archived", "This Build is archived, so its Plan cannot change."],
    [404, "snapshot_not_found", "This snapshot no longer exists."],
  ])("says a %i %s refusal in words and moves focus to it", async (status, code, words) => {
    const fetchMock = restoreCore(() => refused(status, code));
    const { router } = renderAt("/builds/2/history", fetchMock);
    await screen.findByText("Snapshot before apply");
    fireEvent.keyDown(row("Snapshot before apply"), { key: "r" });
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("Could not restore Snapshot before apply.");
    expect(alert.textContent).toContain(words);
    await waitFor(() => expect(document.activeElement?.contains(alert)).toBe(true));
    expect(router.state.location.pathname).toBe("/builds/2/history");
    expect(writes(fetchMock)).toHaveLength(1);
  });

  it("sends a refused restore again with a new key", async () => {
    const answers = [refused(409, "base_changed"), restored()];
    const fetchMock = restoreCore(() => answers.shift()!);
    renderAt("/builds/2/history", fetchMock);
    await screen.findByText("Snapshot before apply");
    fireEvent.keyDown(row("Snapshot before apply"), { key: "r" });
    await screen.findByRole("alert");
    fireEvent.keyDown(row("Snapshot before apply"), { key: "r" });
    await screen.findByRole("dialog", { name: "Accept this draft" });
    const [first, second] = writes(fetchMock);
    expect(second!.key).not.toBe(first!.key);
  });

  it("sends one restore however often R is pressed while it is in flight", async () => {
    let answer!: (response: Response) => void;
    const fetchMock = restoreCore(() => new Promise<Response>((resolve) => (answer = resolve)));
    renderAt("/builds/2/history", fetchMock);
    await screen.findByText("Snapshot before apply");
    fireEvent.keyDown(row("Snapshot before apply"), { key: "r" });
    await waitFor(() => expect(writes(fetchMock)).toHaveLength(1));
    expect((await screen.findByText("Restoring Snapshot before apply.")).getAttribute("role")).toBe(
      "status",
    );
    fireEvent.keyDown(row("Snapshot before apply"), { key: "r" });
    fireEvent.click(screen.getByRole("button", { name: "Restore as draft" }));
    answer(restored());
    await screen.findByRole("dialog", { name: "Accept this draft" });
    expect(writes(fetchMock)).toHaveLength(1);
  });

  it("resends a restore whose answer was lost with the same key and body", async () => {
    let sends = 0;
    const fetchMock = restoreCore(() => {
      sends += 1;
      if (sends === 1) throw new TypeError("Failed to fetch");
      return restored();
    });
    renderAt("/builds/2/history", fetchMock);
    await screen.findByText("Snapshot before apply");
    fireEvent.keyDown(row("Snapshot before apply"), { key: "r" });
    await screen.findByRole("dialog", { name: "Accept this draft" });
    const [first, second] = writes(fetchMock);
    expect(second).toEqual(first);
  });

  it("keeps the key after every send is lost, so Restore again replays it", async () => {
    let lost = true;
    const fetchMock = restoreCore(() => {
      if (lost) throw new TypeError("Failed to fetch");
      return restored();
    });
    renderAt("/builds/2/history", fetchMock);
    await screen.findByText("Snapshot before apply");
    fireEvent.keyDown(row("Snapshot before apply"), { key: "r" });
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain(
      "The restore of Snapshot before apply may not have reached the core.",
    );
    expect(alert.textContent).not.toContain("Could not restore");
    lost = false;
    fireEvent.click(screen.getByRole("button", { name: "Restore as draft" }));
    await screen.findByRole("dialog", { name: "Accept this draft" });
    const sent = writes(fetchMock);
    expect(sent.length).toBeGreaterThan(2);
    expect(new Set(sent.map((w) => w.key)).size).toBe(1);
    expect(new Set(sent.map((w) => JSON.stringify(w.body))).size).toBe(1);
  });

  it.each([
    ["the first answer", 1],
    ["the answer after a lost one", 2],
  ])("does not call a second restore safe once the session ended with %s", async (_, refused) => {
    let sends = 0;
    const fetchMock = restoreCore((_, commit) => {
      sends += 1;
      commit();
      if (sends === refused) return json({ detail: "refused" }, 401);
      throw new TypeError("Failed to fetch");
    });
    renderAt("/builds/2/history", fetchMock);
    await screen.findByText("Snapshot before apply");
    typeSomewhere();
    fireEvent.keyDown(row("Snapshot before apply"), { key: "r" });
    await screen.findByText(/You were signed out\. Copy any text/);
    const lost = await screen.findByText(/may not have reached the core/);
    // Signing in loads the app afresh, and a restore with a new key makes another draft.
    expect(lost.textContent).toContain("look for its draft on the Plan tab");
    expect(lost.textContent).not.toContain("will not make a second draft");
    expect(writes(fetchMock)).toHaveLength(refused);
  });

  it("opens nothing when a replayed restore's draft is no longer open", async () => {
    const fetchMock = restoreCore(() =>
      json(restoredWorkspace({ ...RESTORED, state: "consumed" })),
    );
    const { router } = renderAt("/builds/2/history", fetchMock);
    await screen.findByText("Snapshot before apply");
    fireEvent.keyDown(row("Snapshot before apply"), { key: "r" });
    const status = await screen.findByText(
      /was already restored, and that draft is no longer open/,
    );
    expect(status.getAttribute("role")).toBe("status");
    expect(router.state.location.pathname).toBe("/builds/2/history");
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("sends nothing when the Plan cannot be read first, and does not call it lost", async () => {
    const fetchMock = restoreCore(restored);
    const planDown = vi.fn((path: string, init?: RequestInit) =>
      path === "/api/v2/plans/2/drafts"
        ? Promise.reject(new TypeError("Failed to fetch"))
        : fetchMock(path, init),
    );
    renderAt("/builds/2/history", planDown);
    await screen.findByText("Snapshot before apply");
    fireEvent.keyDown(row("Snapshot before apply"), { key: "r" });
    const alert = await screen.findByRole("alert", undefined, { timeout: 5000 });
    expect(alert.textContent).toContain("Could not restore Snapshot before apply.");
    expect(alert.textContent).toContain("Could not read the Plan before restoring");
    expect(writes(fetchMock)).toEqual([]);
  });

  it("shows Not found when the Build is gone", async () => {
    const fetchMock = restoreCore(() => refused(404, "profile_not_found"));
    renderAt("/builds/2/history", fetchMock);
    await screen.findByText("Snapshot before apply");
    fireEvent.keyDown(row("Snapshot before apply"), { key: "r" });
    expect(await screen.findByRole("heading", { name: "Not found" })).toBeTruthy();
  });

  it("opens no gate on a later visit to the Plan tab", async () => {
    const fetchMock = restoreCore(restored);
    const { router } = renderAt("/builds/2/history", fetchMock);
    await screen.findByText("Snapshot before apply");
    fireEvent.keyDown(row("Snapshot before apply"), { key: "r" });
    const gate = await screen.findByRole("dialog", { name: "Accept this draft" });
    fireEvent.click(within(gate).getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(router.state.location.state).toBeNull();
    await router.navigate("/builds/2/history");
    await router.navigate("/builds/2/plan");
    await screen.findByText(/A draft is open/);
    expect(screen.queryByRole("dialog")).toBeNull();
  });
});

describe("GRE-2505 what was pressed stays with the Build, and the user is not pulled back", () => {
  const settled = () => act(() => new Promise((done) => setTimeout(done, 50)));
  const posted = (fetchMock: ReturnType<typeof core>) =>
    fetchMock.mock.calls.filter(([, init]) => init?.method === "POST").map(([path]) => path);
  const restoring = async () => {
    const answers: { land: (response: Response) => void; lose: () => void }[] = [];
    const fetchMock = restoreCore(
      (_, commit) =>
        new Promise<Response>((land, reject) => {
          const lose = () => {
            commit();
            reject(new TypeError("Failed to fetch"));
          };
          answers.push({ land, lose });
        }),
    );
    const { router, queryClient } = renderAt("/builds/2/history", fetchMock);
    await screen.findByText("Snapshot before apply");
    fireEvent.keyDown(row("Snapshot before apply"), { key: "r" });
    await waitFor(() => expect(answers).toHaveLength(1));
    return { fetchMock, router, queryClient, first: answers[0]! };
  };

  it("sends no second restore after the user left", async () => {
    const { fetchMock, router, first } = await restoring();
    await act(() => router.navigate("/builds/2/sources"));
    first.lose();
    await settled();
    expect(writes(fetchMock)).toHaveLength(1);
  });

  it("shows the restored draft on the open Plan when the restore's answer is lost", async () => {
    const { fetchMock, router, first } = await restoring();
    await act(() => router.navigate("/builds/2/plan"));
    await screen.findByRole("heading", { name: "Plan" });
    await screen.findByRole("button", { name: "Start a draft" });
    first.lose();
    await screen.findByText(/A draft is open/);
    expect(screen.queryByRole("button", { name: "Start a draft" })).toBeNull();
    expect(writes(fetchMock)).toHaveLength(1);
  });

  it.each([
    ["lands", (first: { land: (r: Response) => void }) => first.land(restored())],
    ["loses its answer", (first: { lose: () => void }) => first.lose()],
  ])("shows the draft on a Plan still loading when the restore %s", async (_, finish) => {
    const { fetchMock, router, queryClient, first } = await restoring();
    const inner = fetchMock.getMockImplementation()!;
    let old: (() => void) | undefined;
    fetchMock.mockImplementation((path, init) => {
      const answer = inner(path, init);
      if (old || path !== "/api/v2/plans/2/drafts") return answer;
      return new Promise((done) => (old = () => done(answer)));
    });
    await act(() => router.navigate("/builds/3/history"));
    await act(() => {
      queryClient.removeQueries({ queryKey: ["core", "plan", 2] });
      return router.navigate("/builds/2/plan");
    });
    await waitFor(() => expect(old).toBeTruthy());
    finish(first);
    await settled();
    old!();
    expect(await screen.findByText(/A draft is open/)).toBeTruthy();
  });

  it.each([
    ["lands", (first: { land: (r: Response) => void }) => first.land(restored())],
    ["loses its answer", (first: { lose: () => void }) => first.lose()],
  ])(
    "shows the new next action on an Overview still loading when the restore %s",
    async (_, finish) => {
      const { fetchMock, router, first } = await restoring();
      const overview = overviewOf(fetchMock.getMockImplementation()!);
      fetchMock.mockImplementation(overview.fetchMock);
      await act(() => router.navigate("/builds/2"));
      await waitFor(() => expect(overview.asked()).toBe(true));
      overview.write();
      finish(first);
      await settled();
      overview.answerOld();
      expect(await screen.findByText("New step")).toBeTruthy();
      expect(screen.queryByText("Old step")).toBeNull();
    },
  );

  it.each([
    ["answers", (old: () => Response) => old()],
    ["fails", () => json({}, 404)],
  ])(
    "sends no edit that waits behind another to the restored draft, when the old refresh %s",
    async (_, finish) => {
      let land!: () => void;
      const inner = restoreCore(
        () => new Promise<Response>((done) => (land = () => done(restored()))),
        { open: true },
      );
      const drafts: number[] = [];
      let refuse: (() => void) | undefined;
      let refresh: (() => void) | undefined;
      let slow = false;
      const fetchMock = vi.fn(async (path: string, init?: RequestInit) => {
        if (init?.method === "PUT") {
          drafts.push(JSON.parse(String(init.body)).expected_draft.draft_id);
          if (!refuse) await new Promise<void>((done) => (refuse = done));
          return refused(409, "draft_changed");
        }
        const answer = await inner(path, init);
        if (!slow || path !== "/api/v2/plans/2/drafts") return answer;
        slow = false;
        await new Promise<void>((done) => (refresh = done));
        return finish(() => answer);
      });
      const { router } = renderAt("/builds/2/plan", fetchMock);
      const go = (tab: string) => act(() => router.navigate(`/builds/2/${tab}`));
      await screen.findByText(/A draft is open/);
      await go("history");
      await screen.findByText("Snapshot before apply");
      fireEvent.keyDown(row("Snapshot before apply"), { key: "r" });
      await waitFor(() => expect(land).toBeTruthy());
      slow = true;
      await go("plan");
      await waitFor(() => expect(refresh).toBeTruthy());
      for (const [name, value] of [
        ["Name", "Bracket kit v3"],
        ["Customer", "Beta"],
      ]) {
        const field = screen.getByRole("textbox", { name });
        fireEvent.change(field, { target: { value } });
        fireEvent.blur(field);
      }
      await waitFor(() => expect(refuse).toBeTruthy());
      await go("history");
      land();
      await settled();
      await go("plan");
      refresh!();
      await settled();
      await go("history");
      refuse!();
      await settled();
      await settled();
      expect(drafts.filter((id) => id !== 9)).toEqual([]);
      // What was typed is not lost: the fields keep it, and the Plan says that it is not saved.
      await go("plan");
      await screen.findByText(/^Not saved: .+ Not saved: Name: Bracket kit v3; Customer: Beta\.$/);
      expect(screen.getByRole<HTMLInputElement>("textbox", { name: "Customer" }).value).toBe(
        "Beta",
      );
    },
  );

  it("shows the draft on a Plan loading since before the restore, when its answers are lost", async () => {
    let old: (() => void) | undefined;
    const inner = restoreCore((_, commit) => {
      commit();
      throw new TypeError("Failed to fetch");
    });
    const fetchMock = vi.fn((path: string, init?: RequestInit) => {
      const answer = inner(path, init);
      if (old || path !== "/api/v2/plans/2/drafts") return answer;
      return new Promise<Response>((done) => (old = () => done(answer)));
    });
    const { router } = renderAt("/builds/2/plan", fetchMock);
    await waitFor(() => expect(old).toBeTruthy());
    await act(() => router.navigate("/builds/2/history"));
    await screen.findByText("Snapshot before apply");
    fireEvent.keyDown(row("Snapshot before apply"), { key: "r" });
    await screen.findByText(/may not have reached the core/);
    await act(() => router.navigate("/builds/2/plan"));
    old!();
    expect(await screen.findByText(/A draft is open/)).toBeTruthy();
  });

  it("reads the Plan again when a restore lands during a refresh the user left", async () => {
    const { fetchMock, router, first } = await restoring();
    await act(() => router.navigate("/builds/2/plan"));
    await screen.findByRole("button", { name: "Start a draft" });
    await act(() => router.navigate("/builds/2/sources"));
    const inner = fetchMock.getMockImplementation()!;
    let old: (() => void) | undefined;
    fetchMock.mockImplementation((path, init) => {
      const answer = inner(path, init);
      if (old || path !== "/api/v2/plans/2/drafts") return answer;
      return new Promise((done) => (old = () => done(answer)));
    });
    await act(() => router.navigate("/builds/2/plan"));
    await waitFor(() => expect(old).toBeTruthy());
    await act(() => router.navigate("/builds/2/history"));
    first.land(restored());
    await settled();
    await act(() => router.navigate("/builds/2/plan"));
    old!();
    expect(await screen.findByText(/A draft is open/)).toBeTruthy();
  });

  it("sends a restore although an earlier one lands during the read before it", async () => {
    const { fetchMock, router, queryClient, first } = await restoring();
    await act(() => router.navigate("/builds/2/sources"));
    queryClient.removeQueries({ queryKey: ["core", "plan", 2] });
    const inner = fetchMock.getMockImplementation()!;
    let read: (() => void) | undefined;
    fetchMock.mockImplementation((path, init) => {
      if (read || path !== "/api/v2/plans/2/drafts") return inner(path, init);
      return new Promise((done) => (read = () => done(inner(path, init))));
    });
    await act(() => router.navigate("/builds/2/history"));
    await screen.findByText("Snapshot before apply");
    fireEvent.keyDown(row("Snapshot before apply"), { key: "r" });
    await waitFor(() => expect(read).toBeTruthy());
    first.land(restored());
    await settled();
    read!();
    await waitFor(() => expect(writes(fetchMock)).toHaveLength(2));
    expect(screen.queryByText(/Could not read the Plan/)).toBeNull();
  });

  it("sends no restore when the user left during the read before it", async () => {
    const inner = restoreCore(restored);
    let read: (() => void) | undefined;
    const fetchMock = core((path, init) =>
      read || !path.startsWith("/api/v2/plans/2/drafts")
        ? inner(path, init)
        : new Promise<Response>((done) => (read = () => done(inner(path, init)))),
    );
    const { router } = renderAt("/builds/2/history", fetchMock);
    await screen.findByText("Snapshot before apply");
    fireEvent.keyDown(row("Snapshot before apply"), { key: "r" });
    await waitFor(() => expect(read).toBeTruthy());
    await act(() => router.navigate("/builds/2/sources"));
    act(() => read!());
    await settled();
    expect(writes(fetchMock)).toEqual([]);
  });

  it("shows no draft as open that the read before a restore knew to be accepted (GRE-2573)", async () => {
    let isAccepted = false;
    const held: (() => void)[] = [];
    let slow = false;
    const inner = restoreCore(restored, { open: true });
    const fetchMock = core((path, init) => {
      if (path !== "/api/v2/plans/2/drafts") return inner(path, init);
      const answer = isAccepted ? json({ profile_id: 2, drafts: [] }) : inner(path, init);
      if (!slow) return answer;
      return new Promise<Response>((done) => held.push(() => done(answer)));
    });
    const { router } = renderAt("/builds/2/plan", fetchMock);
    const go = (tab: string) => act(() => router.navigate(`/builds/2/${tab}`));
    await screen.findByText(/A draft is open/);
    await go("history");
    await screen.findByText("Snapshot before apply");
    slow = true;
    await go("plan");
    await waitFor(() => expect(held).toHaveLength(1));
    // Accepted in another window.
    isAccepted = true;
    await go("history");
    fireEvent.keyDown(row("Snapshot before apply"), { key: "r" });
    await waitFor(() => expect(held).toHaveLength(2));
    await go("plan");
    slow = false;
    act(() => held[1]!());
    await settled();
    act(() => held[0]!());
    expect(await screen.findByRole("button", { name: "Start a draft" })).toBeTruthy();
    expect(screen.queryByText(/A draft is open/)).toBeNull();
    expect(writes(fetchMock)).toEqual([]);
  });

  it("stays where the user went when the restore lands, and the Plan tab has the draft", async () => {
    const { router, first } = await restoring();
    await act(() => router.navigate("/builds/2/sources"));
    first.land(restored());
    await settled();
    expect(router.state.location.pathname).toBe("/builds/2/sources");
    await act(() => router.navigate("/builds/2/plan"));
    expect(await screen.findByRole("button", { name: "Review and accept" })).toBeTruthy();
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("sends an Undo again to the Build it was pressed in", async () => {
    let lose!: () => void;
    const burst = undoable();
    const fetchMock = core((path, init) =>
      init?.method === "POST" && !lose
        ? new Promise<Response>((_, reject) => (lose = () => reject(new TypeError("Lost"))))
        : burst(path, init),
    );
    const { router } = renderAt("/builds/2/history", fetchMock);
    fireEvent.click(await screen.findByRole("button", { name: "Undo" }));
    await waitFor(() => expect(lose).toBeTruthy());
    await act(() => router.navigate("/builds/3/history"));
    lose();
    await waitFor(() => expect(posted(fetchMock)).toHaveLength(2));
    expect(new Set(posted(fetchMock))).toEqual(new Set([UNDO_PATH]));
  });
});
