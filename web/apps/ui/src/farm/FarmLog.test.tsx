import type { FarmLogPage, FarmPrinterList, Health, SendQueue } from "@print-partner/rust-client";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { createMemoryRouter } from "react-router";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App, createQueryClient } from "../App";
import { routes } from "../routes";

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

const requested = (fetchMock: ReturnType<typeof core>) => fetchMock.mock.calls.map(([p]) => p);

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

type Entry = FarmLogPage["entries"][number];
type Undo = Entry["undo"];

const ALLOWED: Undo = { undoable: true, reason: null, detail: null };
const refused = (reason: NonNullable<Undo["reason"]>, detail: string | null = null): Undo => ({
  undoable: false,
  reason,
  detail,
});

const entry = (
  kind: Entry["kind"],
  id: string,
  minute: number,
  summary: string,
  undo: Undo,
): Entry => ({
  id: `${kind}:${id}`,
  kind,
  at: `2026-11-05T10:${String(minute).padStart(2, "0")}:00.000Z`,
  summary,
  build_ids: [2],
  printer_ids: ["voron"],
  units_confirmed: kind === "checkoff_burst" ? 3 : null,
  units_rejected: kind === "checkoff_burst" ? 0 : null,
  undoes: kind === "checkoff_burst_undo" ? "checkoff_burst:1" : null,
  send_state: kind === "send" ? "done" : null,
  undo,
});

const BURST = entry("checkoff_burst", "3", 40, "Verified 1 bed on Voron 2.4", ALLOWED);
const UNDONE = entry(
  "checkoff_burst_undo",
  "4",
  45,
  "Undid the burst on Voron 2.4",
  refused("undo_entry"),
);
const PAGE: FarmLogPage = {
  entries: [
    BURST,
    entry("send", "q-1", 30, "Sent plate 1 to Voron 2.4", refused("printer_command")),
    entry(
      "checkoff_burst",
      "2",
      20,
      "Verified 2 beds on Trident",
      refused("state_changed", "Checkoff changed since this burst"),
    ),
    entry("checkoff_burst", "1", 10, "Verified 1 bed on Trident", refused("already_undone")),
  ],
  next_cursor: null,
};

const VORON: FarmPrinterList["printers"][number] = {
  id: "voron",
  name: "Voron 2.4",
  model: "Voron 2.4",
  integration: null,
  state: { execution: "idle", bed_clear: "clear", display: "ready" },
  reason: null,
  last_heard_at: null,
  progress_percent: null,
  loaded_filaments: [],
};

const QUEUED: SendQueue["items"][number] = {
  id: "a",
  filename: "a.gcode",
  state: "queued",
  profile_id: null,
  printer_id: "voron",
  start: false,
  wait_for_idle: false,
  unit_count: 0,
  created_at: null,
  updated_at: null,
  error: null,
  upload_job_id: null,
  outcome_unknown: false,
};

/** The log, and after an undo the log with the burst undone and its undo entry on top. */
/** `undoAnswer` answers each undo POST; it calls `land` when the core applied that undo. */
function farmLog(
  undoAnswer: (land: () => void) => Response = (land) => {
    land();
    return json(UNDONE);
  },
) {
  let undone = false;
  const handler: Handler = (path, init) => {
    if (path === "/api/v2/farm-log/checkoff_burst%3A3/undo" && init?.method === "POST") {
      return undoAnswer(() => {
        undone = true;
      });
    }
    if (path === "/api/v2/printers") return json({ printers: [VORON] });
    if (path !== "/api/v2/farm-log") return json({ title: "Not Found", status: 404 }, 404);
    if (!undone) return json(PAGE);
    return json({
      ...PAGE,
      entries: [UNDONE, { ...BURST, undo: refused("already_undone") }, ...PAGE.entries.slice(1)],
    });
  };
  return core(handler);
}

const row = (summary: string) => screen.getByText(summary).closest("tr")!;

describe("UI8-04 farm log with undo where allowed", () => {
  it("takes an empty log back to Farm without writing", async () => {
    const fetchMock = core(() => json({ entries: [], next_cursor: null }));
    renderAt("/farm/log", fetchMock);
    const link = await screen.findByRole("link", { name: "View Farm" });
    expect(link.getAttribute("href")).toBe("/farm");
    expect(screen.queryByRole("button", { name: "Undo" })).toBeNull();
    expect(fetchMock.mock.calls.every(([, init]) => !init?.method || init.method === "GET")).toBe(
      true,
    );
  });

  it("lists printer and queue actions with Undo only where the core allows it", async () => {
    renderAt("/farm/log", farmLog());
    await screen.findByText("Verified 1 bed on Voron 2.4");
    expect(
      within(row("Verified 1 bed on Voron 2.4")).getByRole("button", { name: "Undo" }),
    ).toBeTruthy();
    expect(screen.getAllByRole("button", { name: "Undo" })).toHaveLength(1);
    expect(row("Sent plate 1 to Voron 2.4").lastElementChild!.textContent).toBe(
      "Not undoableA printer command cannot be undone",
    );
    expect(row("Verified 2 beds on Trident").lastElementChild!.textContent).toBe(
      "Not undoableCheckoff changed sinceCheckoff changed since this burst",
    );
    expect(row("Verified 1 bed on Trident").lastElementChild!.textContent).toBe(
      "Not undoableAlready undone",
    );
    expect(
      within(row("Sent plate 1 to Voron 2.4"))
        .getByRole("link", { name: "Build 2" })
        .getAttribute("href"),
    ).toBe("/builds/2/history");
    const cells = row("Sent plate 1 to Voron 2.4").querySelectorAll("td");
    await waitFor(() => expect(cells[2]!.textContent).toBe("Voron 2.4"));
  });

  it("undoes a queue change once, though the first answer was lost", async () => {
    const moved = entry("queue_move", "4", 50, "Moved a.gcode from Trident to Voron", ALLOWED);
    const older = entry(
      "queue_reorder",
      "3",
      40,
      "Changed the place of b.gcode",
      refused("queue_changed"),
    );
    let posts = 0;
    const fetchMock = core((path, init) => {
      if (path === "/api/v2/farm-log/queue_move%3A4/undo" && init?.method === "POST") {
        posts += 1;
        if (posts === 1) throw new TypeError("connection reset");
        return json(
          {
            title: "Conflict",
            status: 409,
            detail: "This change was already undone",
            code: "already_undone",
          },
          409,
        );
      }
      if (path === "/api/v2/farm-log") return json({ entries: [moved, older], next_cursor: null });
      return json({ title: "Not Found", status: 404 }, 404);
    });
    renderAt("/farm/log", fetchMock);
    await screen.findByText("Moved a.gcode from Trident to Voron");
    expect(row("Changed the place of b.gcode").lastElementChild!.textContent).toBe(
      "Not undoableThe send queue changed since",
    );
    fireEvent.click(
      within(row("Moved a.gcode from Trident to Voron")).getByRole("button", { name: "Undo" }),
    );
    expect(await screen.findByText("Undid the queue move.", {}, { timeout: 5000 })).toBeTruthy();
    expect(posts).toBe(2);
    expect(screen.queryByRole("alert")).toBeNull();
  });

  /** A queue whose re-queue answers wait for `answer`, and a log that offers its undo. */
  function requeueThenLog(version: number, undo: (post: number) => Response) {
    let queue = 7;
    let posts = 0;
    let readable = true;
    let deliver = () => {};
    const logged = entry("queue_requeue", "8", 50, "Queued a.gcode again for Voron", ALLOWED);
    const added = { ...QUEUED, id: "a-again" };
    const fetchMock = core((path, init) => {
      if (path.endsWith("/requeue")) {
        queue = version;
        const receipt = { item: added, version, undo_token: "tok-requeue" };
        return new Promise((done) => (deliver = () => done(json(receipt))));
      }
      if (path.endsWith("/undo") && init?.method === "POST") {
        posts += 1;
        const answer = undo(posts);
        if (answer.ok) queue += 1;
        return answer;
      }
      if (path === "/api/v2/farm-log") return json({ entries: [logged], next_cursor: null });
      if (path === "/api/v2/printers") return json({ printers: [VORON] });
      if (path === "/api/v2/printer-checkoff") return json({ results: [] });
      if (path === "/api/v2/printer-send-queue")
        return readable
          ? json({ items: [{ ...QUEUED, state: "done" }], version: queue })
          : json({ title: "Unavailable", status: 503 }, 503);
      return json({ title: "Not Found", status: 404 }, 404);
    });
    const { router, queryClient } = renderAt("/farm", fetchMock);
    return {
      queryClient,
      queueReads: () =>
        requested(fetchMock).filter((path) => path === "/api/v2/printer-send-queue").length,
      setReadable: (now: boolean) => (readable = now),
      requeue: async () => {
        fireEvent.click(await screen.findByRole("button", { name: "Re-queue: a.gcode" }));
        await waitFor(() => expect(queue).toBe(version));
      },
      deliver: () => act(async () => deliver()),
      go: (path: string) => act(() => router.navigate(path)),
      undoInLog: async () => {
        fireEvent.click(await screen.findByRole("button", { name: "Undo" }));
        await screen.findByText(/^Undid/, {}, { timeout: 5000 });
      },
      bar: async () => {
        const group = await screen.findByRole("group", { name: "Queue changes" });
        return within(group).queryByText(/^Last change:/)?.textContent ?? null;
      },
    };
  }

  it.each(["before", "after"])(
    "leaves no Undo on Farm for a change undone here, its own answer arriving %s the undo",
    async (when) => {
      const undone = entry("queue_undo", "9", 51, "Undid: the re-queue", refused("undo_entry"));
      const app = requeueThenLog(8, () => json(undone));
      await app.requeue();
      if (when === "before") {
        await app.deliver();
        expect(await app.bar()).toBe("Last change: Re-queued a.gcode on Voron 2.4");
      }
      await app.go("/farm/log");
      await app.undoInLog();
      if (when === "after") await app.deliver();
      await app.go("/farm");
      await waitFor(async () => expect(await app.bar()).toBeNull());
    },
  );

  it("does not bring the spent Undo back on Today once the queue read has aged out", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      const undone = entry("queue_undo", "9", 51, "Undid: the re-queue", refused("undo_entry"));
      const app = requeueThenLog(8, () => json(undone));
      await app.requeue();
      await app.deliver();
      await app.go("/farm/log");
      await app.undoInLog();
      await waitFor(() => expect(app.queryClient.isFetching()).toBe(0));
      await act(() => vi.advanceTimersByTimeAsync(6 * 60_000));
      await app.go("/today");
      expect(await app.bar()).toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it("offers no Undo on Today until the queue is read again after an undo here", async () => {
    const undone = entry("queue_undo", "9", 51, "Undid: the re-queue", refused("undo_entry"));
    const app = requeueThenLog(8, () => json(undone));
    await app.requeue();
    await app.deliver();
    await app.go("/farm/log");
    await waitFor(() => expect(app.queryClient.isFetching()).toBe(0));
    app.setReadable(false);
    await app.undoInLog();
    await waitFor(() => expect(app.queryClient.isFetching()).toBe(0));
    const before = app.queueReads();
    await app.go("/today");
    expect(await app.bar()).toBeNull();
    await waitFor(() => expect(app.queueReads()).toBeGreaterThan(before));
    app.setReadable(true);
    await act(() => app.queryClient.invalidateQueries({ queryKey: ["core", "send-queue"] }));
    expect(await app.bar()).toBeNull();
  });

  it("keeps Farm's newer Undo when an entry here turns out undone in another tab", async () => {
    const app = requeueThenLog(10, (post) => {
      if (post === 1) throw new TypeError("connection reset");
      return json({ title: "Conflict", status: 409, code: "already_undone" }, 409);
    });
    await app.requeue();
    await app.deliver();
    await app.go("/farm/log");
    await app.undoInLog();
    await app.go("/farm");
    expect(await app.bar()).toBe("Last change: Re-queued a.gcode on Voron 2.4");
  });

  it("undoes a burst with a bodyless POST and reloads the log", async () => {
    const fetchMock = farmLog();
    renderAt("/farm/log", fetchMock);
    await screen.findByText("Verified 1 bed on Voron 2.4");
    fireEvent.click(
      within(row("Verified 1 bed on Voron 2.4")).getByRole("button", { name: "Undo" }),
    );
    const status = await screen.findByText("Undid the burst on Voron 2.4", { selector: "p" });
    expect(status.getAttribute("role")).toBe("status");
    await screen.findByText("Undid the burst on Voron 2.4", { selector: "span" });
    const post = fetchMock.mock.calls.find(([, init]) => init?.method === "POST")!;
    expect(post[0]).toBe("/api/v2/farm-log/checkoff_burst%3A3/undo");
    expect(post[1]!.body).toBeUndefined();
    expect(row("Verified 1 bed on Voron 2.4").lastElementChild!.textContent).toBe(
      "Not undoableAlready undone",
    );
    expect(requested(fetchMock).filter((p) => p === "/api/v2/farm-log")).toHaveLength(2);
  });

  it("says why a refused undo failed and reloads the log", async () => {
    const detail = "Checkoff changed since this burst: a later change on its Parts depends on it";
    renderAt(
      "/farm/log",
      farmLog(() => json({ type: "about:blank", title: "Conflict", status: 409, detail }, 409)),
    );
    await screen.findByText("Verified 1 bed on Voron 2.4");
    fireEvent.click(screen.getByRole("button", { name: "Undo" }));
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("Could not undo the checkoff burst.");
    expect(alert.textContent).toContain(detail);
  });

  it("sends one undo however often Undo is clicked while it is in flight", async () => {
    const fetchMock = farmLog();
    renderAt("/farm/log", fetchMock);
    await screen.findByText("Verified 1 bed on Voron 2.4");
    const button = screen.getByRole("button", { name: "Undo" });
    fireEvent.click(button);
    fireEvent.click(button);
    await screen.findByText("Undid the burst on Voron 2.4", { selector: "p" });
    expect(fetchMock.mock.calls.filter(([, init]) => init?.method === "POST")).toHaveLength(1);
    expect(document.activeElement?.textContent).toBe("Undid the burst on Voron 2.4");
  });

  it("sends no second undo while the log reloads after the first", async () => {
    let posts = 0;
    let reloaded: (response: Response) => void = () => {};
    const fetchMock = core((path, init) => {
      if (path === "/api/v2/farm-log/checkoff_burst%3A3/undo" && init?.method === "POST") {
        posts += 1;
        return json(UNDONE);
      }
      if (path !== "/api/v2/farm-log") return json({ title: "Not Found", status: 404 }, 404);
      if (posts === 0) return json(PAGE);
      return new Promise<Response>((resolve) => {
        reloaded = resolve;
      });
    });
    renderAt("/farm/log", fetchMock);
    await screen.findByText("Verified 1 bed on Voron 2.4");
    fireEvent.click(screen.getByRole("button", { name: "Undo" }));
    // The undo answered and the reload started but has not answered, so the old row and
    // its Undo are still on screen.
    await vi.waitFor(() =>
      expect(requested(fetchMock).filter((p) => p === "/api/v2/farm-log")).toHaveLength(2),
    );
    fireEvent.click(
      within(row("Verified 1 bed on Voron 2.4")).getByRole("button", { name: "Undo" }),
    );
    reloaded(
      json({
        ...PAGE,
        entries: [UNDONE, { ...BURST, undo: refused("already_undone") }, ...PAGE.entries.slice(1)],
      }),
    );
    await screen.findByText("Undid the burst on Voron 2.4", { selector: "p" });
    expect(posts).toBe(1);
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("counts an undo whose answer was lost as done when the resend finds it already undone", async () => {
    let sends = 0;
    const fetchMock = farmLog((land) => {
      sends += 1;
      // The first send lands, but its answer is lost on the way back.
      if (sends === 1) {
        land();
        throw new TypeError("Failed to fetch");
      }
      return json(
        { title: "Conflict", status: 409, detail: "This Checkoff burst was already undone" },
        409,
      );
    });
    renderAt("/farm/log", fetchMock);
    await screen.findByText("Verified 1 bed on Voron 2.4");
    fireEvent.click(screen.getByRole("button", { name: "Undo" }));
    expect((await screen.findByText("Undid the checkoff burst.")).getAttribute("role")).toBe(
      "status",
    );
    expect(screen.queryByRole("alert")).toBeNull();
    expect(sends).toBe(2);
    await screen.findByText("Undid the burst on Voron 2.4", { selector: "span" });
    expect(row("Verified 1 bed on Voron 2.4").lastElementChild!.textContent).toBe(
      "Not undoableAlready undone",
    );
    expect(screen.queryByRole("button", { name: "Undo" })).toBeNull();
  });

  it("says an undo may not have reached the core when every send is lost", async () => {
    const fetchMock = farmLog(() => {
      throw new TypeError("Failed to fetch");
    });
    renderAt("/farm/log", fetchMock);
    await screen.findByText("Verified 1 bed on Voron 2.4");
    fireEvent.click(screen.getByRole("button", { name: "Undo" }));
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain(
      "The undo of the checkoff burst may not have reached the core.",
    );
    expect(alert.textContent).not.toContain("Could not undo");
  });

  it("with the Farm module off, says what it would show", async () => {
    const fetchMock = core(() => json(PAGE), "off");
    renderAt("/farm/log", fetchMock);
    expect(await screen.findByText("The Farm module is off.")).toBeTruthy();
    expect(requested(fetchMock)).not.toContain("/api/v2/farm-log");
  });
});
