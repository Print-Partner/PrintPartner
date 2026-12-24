import type { FarmPrinterList, Health, PrinterConfig, SendQueue } from "@print-partner/rust-client";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import axe from "axe-core";
import { createMemoryRouter } from "react-router";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App, createQueryClient } from "../App";
import { overviewOf } from "../core/overview.test-utils";
import { routes } from "../routes";
import { fileNames } from "./queueMove";

const QUEUE = "/api/v2/printer-send-queue";
const json = (body: unknown, status = 200) => Response.json(body, { status });
const health = (farm: "on" | "off" = "on"): Health =>
  ({
    ok: true,
    authenticated: true,
    authentication_required: true,
    capabilities: [],
    multi_user: false,
    registration_open: false,
    modules: [
      { module: "farm", state: farm },
      { module: "spoolman", state: "off", reason: "default_off" },
    ],
  }) as Health;

type Item = SendQueue["items"][number];
const plate = (id: string, printer: string, state: Item["state"] = "queued"): Item => ({
  id,
  filename: `${id}.gcode`,
  state,
  profile_id: null,
  printer_id: printer,
  start: false,
  wait_for_idle: false,
  unit_count: 0,
  created_at: null,
  updated_at: null,
  error: null,
  upload_job_id: null,
  outcome_unknown: false,
});

const slot = (filament: string) => ({ slot: 1, filament_color_id: filament, label: filament });
const printers: FarmPrinterList["printers"] = [
  ["p1", "Core One 1", "Core One", [slot("f:red")]],
  ["p2", "Core One 2", "Core One", [slot("f:red")]],
  ["p3", "MK4", "MK4", []],
  ["p4", "Core One 3", "core one ", [slot("f:blue")]],
].map(([id, name, model, loaded]) => ({
  id: id as string,
  name: name as string,
  model: model as string,
  integration: null,
  state: { execution: "idle", bed_clear: "clear", display: "ready" },
  reason: null,
  last_heard_at: null,
  progress_percent: null,
  loaded_filaments: loaded as FarmPrinterList["printers"][number]["loaded_filaments"],
}));
const config = (p: (typeof printers)[number]): PrinterConfig => ({
  id: p.id,
  name: p.name,
  model: p.model,
  integration_id: null,
  bed_width_mm: 250,
  bed_depth_mm: p.model === "MK4" ? 210 : 220,
  bed_height_mm: 270,
  margin_mm: 5,
  max_filament_slots: 1,
});

type Call = { path: string; body: unknown };

function serve({
  items = [plate("a", "p1"), plate("b", "p1"), plate("c", "p1"), plate("d", "p1", "done")],
  version = 7 as number | null,
  filaments = { a: "f:red", b: "f:red" } as Record<string, string>,
  answer,
  hold,
}: {
  items?: Item[];
  version?: number | null;
  filaments?: Record<string, string>;
  answer?: (call: Call) => Response | Promise<Response> | undefined;
  /** Awaited before each queue read once a POST was sent: holds the reread back. */
  hold?: () => Promise<void>;
} = {}) {
  let queue = items;
  let at = version ?? undefined;
  const posts: Call[] = [];
  const undo = new Map<string, Item[]>();
  const change = (next: Item[]) => {
    const token = `tok-${posts.length}`;
    undo.set(token, queue);
    queue = next;
    at = (at ?? 0) + 1;
    return token;
  };
  const fetchMock = vi.fn(async (path: string, init?: RequestInit) => {
    if (init?.method === "POST") {
      const call = { path, body: JSON.parse(String(init.body)) as Record<string, unknown> };
      posts.push(call);
      const custom = answer?.(call);
      if (custom) return custom;
      const again = /\/items\/([^/]+)\/requeue$/.exec(path);
      if (again) {
        const item = queue.find((q) => q.id === again[1])!;
        const added = { ...item, id: `${item.id}-again`, state: "queued" as const };
        const undoToken = change([...queue, added]);
        return json({ item: added, version: at, undo_token: undoToken });
      }
      if (path === `${QUEUE}/undo`) {
        const before = undo.get(call.body.undo_token as string)!;
        undo.clear();
        queue = before;
        at = (at ?? 0) + 1;
        return json({ items: queue, version: at });
      }
      const reorder = /\/items\/([^/]+)\/position$/.exec(path);
      if (reorder) {
        const item = queue.find((q) => q.id === reorder[1])!;
        const rest = queue.filter((q) => q !== item);
        const line = rest.filter((q) => q.state === "queued" && q.printer_id === item.printer_id);
        const to = call.body.to_top ? 0 : (call.body.position as number);
        const before = line[to];
        const undoToken = change(
          before
            ? [...rest.slice(0, rest.indexOf(before)), item, ...rest.slice(rest.indexOf(before))]
            : [...rest, item],
        );
        return json({ item, version: at, undo_token: undoToken });
      }
      return json({}, 405);
    }
    if (path === "/health") return json(health());
    if (path === "/api/v2/printers") return json({ printers });
    const one = /^\/api\/v2\/printers\/([^/]+)$/.exec(path);
    if (one) return json(config(printers.find((p) => p.id === one[1])!));
    if (path === QUEUE && posts.length > 0) await hold?.();
    if (path === QUEUE)
      return json(at === undefined ? { items: queue } : { items: queue, version: at });
    if (path === "/api/v2/schedule") {
      const blocks = Object.entries(filaments).map(([id, filament], ordinal) => ({
        id,
        kind: "queued",
        filament_color_id: filament,
        ordinal,
        build_name: null,
        color_hex: null,
        estimated_duration_seconds: null,
        estimated_end_at: null,
        filament_label: null,
        filename: `${id}.gcode`,
        grams: null,
        grams_basis: null,
        parts: [],
        profile_id: null,
        progress_percent: null,
        started_at: null,
      }));
      const p1 = printers[0]!;
      return json({
        generated_at: "2026-12-11T13:00:00Z",
        printers: [
          {
            printer_id: p1.id,
            printer_name: p1.name,
            state: p1.state,
            loaded_filaments: [],
            blocks,
          },
        ],
      });
    }
    return json({}, 404);
  });
  vi.stubGlobal("fetch", fetchMock);
  const queryClient = createQueryClient();
  queryClient.setDefaultOptions({ queries: { retry: false } });
  const router = createMemoryRouter(routes, { initialEntries: ["/farm"] });
  render(<App router={router} queryClient={queryClient} />);
  return {
    posts,
    reads: () => fetchMock.mock.calls.filter(([p, i]) => p === QUEUE && !i?.method).length,
    setQueue: (next: Item[], v: number) => ((queue = next), (at = v)),
    queryClient,
    fetchMock,
    router,
  };
}

const grid = () => screen.findByRole("grid", { name: "Send queue" });
const rowOf = (name: string) => screen.getByRole("row", { name: new RegExp(`${name}\\.gcode`) });
const order = () =>
  within(screen.getByRole("grid", { name: "Send queue" }))
    .getAllByRole("row")
    .slice(1)
    .map((row) => within(row).getByRole("button", { name: /^\w+\.gcode$/ }).textContent);
const queueAxe = async () =>
  (
    await axe.run(screen.getByRole("region", { name: "Send queue" }), {
      runOnly: { type: "tag", values: ["wcag2a", "wcag2aa", "wcag22aa"] },
    })
  ).violations;
const moveToCoreOne2 = async (name: string) => {
  fireEvent.click(await screen.findByRole("checkbox", { name: `Select ${name}.gcode` }));
  const open = screen.getByRole("button", { name: "Move to printer…" });
  // As a real click does.
  open.focus();
  fireEvent.click(open);
  fireEvent.click(await screen.findByRole("button", { name: "Core One 2" }));
};
const announced = () =>
  within(screen.getByRole("region", { name: "Send queue" }))
    .getAllByRole("status")
    .map((s) => s.textContent)
    .join(" ");

function motion(reduce: boolean) {
  vi.stubGlobal("matchMedia", (query: string) => ({
    matches: reduce && query === "(prefers-reduced-motion: reduce)",
    media: query,
    addEventListener: vi.fn(),
    removeEventListener: vi.fn(),
  }));
}

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

describe("selection", () => {
  it("selects with the checkbox, Space, Shift+Down and Ctrl+A, and Esc clears", async () => {
    serve();
    const table = await grid();
    await within(table).findByText("a.gcode");
    expect(table.getAttribute("aria-multiselectable")).toBe("true");
    expect(rowOf("d").hasAttribute("aria-selected")).toBe(false);

    fireEvent.click(within(rowOf("a")).getByRole("checkbox", { name: "Select a.gcode" }));
    expect(rowOf("a").getAttribute("aria-selected")).toBe("true");
    const bar = screen.getByRole("group", { name: "Selected plates" });
    expect(within(bar).getByText("1 selected")).toBeTruthy();

    fireEvent.keyDown(rowOf("a"), { key: "ArrowDown", shiftKey: true });
    expect(document.activeElement).toBe(rowOf("b"));
    expect(within(bar).getByText("2 selected")).toBeTruthy();
    fireEvent.keyDown(rowOf("b"), { key: "ArrowDown" });
    fireEvent.keyDown(rowOf("c"), { key: " " });
    expect(within(bar).getByText("3 selected")).toBeTruthy();

    fireEvent.keyDown(rowOf("c"), { key: "Escape" });
    expect(screen.queryByRole("group", { name: "Selected plates" })).toBeNull();
    expect(announced()).toContain("Selection cleared.");

    fireEvent.keyDown(rowOf("c"), { key: "a", ctrlKey: true });
    expect(screen.getByText("3 selected")).toBeTruthy();
    expect(rowOf("d").hasAttribute("aria-selected")).toBe(false);
    fireEvent.click(screen.getByRole("button", { name: "Clear selection" }));
    expect(screen.queryByText("3 selected")).toBeNull();
  });

  it("keeps Move to printer focusable with a reason when the core gives no queue version", async () => {
    serve({ version: null });
    fireEvent.click(await screen.findByRole("checkbox", { name: "Select a.gcode" }));
    const move = screen.getByRole("button", { name: "Move to printer…" });
    expect(move.getAttribute("aria-disabled")).toBe("true");
    expect(move.hasAttribute("disabled")).toBe(false);
    const reason = document.getElementById(move.getAttribute("aria-describedby")!);
    expect(reason?.textContent).toContain("did not report the queue version");
    fireEvent.click(move);
    expect(screen.queryByRole("dialog")).toBeNull();
  });
});

describe("bulk move", () => {
  it("explains blocked printers, sends the read version and announces moved and skipped", async () => {
    const { posts, reads } = serve({
      answer: ({ path }) =>
        path === `${QUEUE}/move`
          ? json({
              moved: [{ ...plate("a", "p2") }],
              skipped: [{ id: "b", reason: "profile_mismatch" }],
              version: 8,
            })
          : undefined,
    });
    fireEvent.click(await screen.findByRole("checkbox", { name: "Select a.gcode" }));
    fireEvent.click(screen.getByRole("checkbox", { name: "Select b.gcode" }));
    fireEvent.click(screen.getByRole("button", { name: "Move to printer…" }));
    const dialog = await screen.findByRole("dialog", { name: "Move 2 plates to a printer" });
    const targets = within(await within(dialog).findByRole("list", { name: "Target printers" }));
    const target = (name: string) => targets.getByRole("button", { name });
    const why = (name: string) =>
      document.getElementById(target(name).getAttribute("aria-describedby") ?? "")?.textContent;

    expect(target("Core One 1").getAttribute("aria-disabled")).toBe("true");
    expect(why("Core One 1")).toBe("Cannot take these plates: already on this printer.");
    expect(why("MK4")).toBe("Cannot take these plates: profile mismatch.");
    // Model compares trimmed and in any case, so Core One 3 shares the profile but not the filament.
    expect(why("Core One 3")).toBe("Cannot take these plates: wrong filament loaded.");
    for (const name of ["Core One 1", "MK4", "Core One 3"]) {
      expect(target(name).hasAttribute("disabled")).toBe(false);
      fireEvent.click(target(name));
    }
    expect(posts).toEqual([]);
    expect(target("Core One 2").hasAttribute("aria-disabled")).toBe(false);
    const results = await axe.run(dialog, {
      runOnly: { type: "tag", values: ["wcag2a", "wcag2aa", "wcag22aa"] },
    });
    expect(results.violations).toEqual([]);

    const before = reads();
    fireEvent.click(target("Core One 2"));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(posts).toEqual([
      {
        path: `${QUEUE}/move`,
        body: { expected_version: 7, item_ids: ["a", "b"], target_printer_id: "p2" },
      },
    ]);
    expect(announced()).toContain("Moved 1 plate to Core One 2 (1 skipped: profile mismatch).");
    expect(reads()).toBeGreaterThan(before);
    expect(screen.queryByRole("group", { name: "Selected plates" })).toBeNull();
  });

  it("does not guess a filament the Build never recorded", async () => {
    const { posts } = serve({
      filaments: {},
      answer: () => json({ moved: [plate("c", "p4")], skipped: [], version: 8 }),
    });
    fireEvent.click(await screen.findByRole("checkbox", { name: "Select c.gcode" }));
    fireEvent.click(screen.getByRole("button", { name: "Move to printer…" }));
    const target = await screen.findByRole("button", { name: "Core One 3" });
    expect(target.hasAttribute("aria-disabled")).toBe(false);
    fireEvent.click(target);
    await waitFor(() => expect(posts).toHaveLength(1));
    await waitFor(() => expect(announced()).toContain("Moved 1 plate to Core One 3."));
  });

  it("says a changed queue moved nothing and reloads it on request", async () => {
    const { reads } = serve({
      answer: () =>
        json(
          { title: "Queue changed", code: "version_changed", status: 409, type: "conflict" },
          409,
        ),
    });
    fireEvent.click(await screen.findByRole("checkbox", { name: "Select c.gcode" }));
    fireEvent.click(screen.getByRole("button", { name: "Move to printer…" }));
    fireEvent.click(await screen.findByRole("button", { name: "Core One 2" }));
    await screen.findByText(
      /^The core refused to move c\.gcode to Core One 2, because the queue changed since it was loaded\./,
    );
    const before = reads();
    fireEvent.click(screen.getByRole("button", { name: "Reload queue" }));
    await waitFor(() => expect(reads()).toBe(before + 1));
    expect(screen.queryByText(/refused to move/)).toBeNull();
  });

  /** Each notice above the queue is an alert of its own, so that a new one is read out alone. */
  const noticeTexts = () =>
    [...document.querySelectorAll(".pp-queue-notice [role=alert]")].map((one) => one.textContent);

  it.each([
    ["in the open picker", false, "Nothing moved: No such printer."],
    [
      "on the page once the picker is closed",
      true,
      "The core refused to move c.gcode to Core One 2: No such printer.",
    ],
  ])("says a refusal once, %s", async (_, isClosed, text) => {
    let answer = (_: Response) => {};
    const { posts } = serve({ answer: () => new Promise((done) => (answer = done)) });
    await moveToCoreOne2("c");
    await waitFor(() => expect(posts).toHaveLength(1));
    if (isClosed) fireEvent.keyDown(screen.getByRole("dialog"), { key: "Escape" });
    await waitFor(() => expect(screen.queryByRole("dialog") === null).toBe(isClosed));
    const refusal = { title: "Not Found", code: "printer_unknown", status: 404, type: "gone" };
    await act(async () => answer(json({ ...refusal, detail: "No such printer." }, 404)));
    const said = await screen.findAllByText(/No such printer/);
    expect(said.map(({ textContent }) => textContent)).toEqual([text]);
    expect(said[0]!.closest("[role=dialog]") === null).toBe(isClosed);
    expect(said[0]!.closest("[role=alert]")).toBeTruthy();
    expect(document.activeElement).not.toBe(document.body);
  });

  it.each([
    ["moved", false, []],
    [
      "lost its answer",
      true,
      [expect.stringMatching(/did not arrive, so c\.gcode may have moved to Core One 3\./)],
    ],
  ])(
    "names the Move that a late refusal is about when a later one %s",
    async (_, isLost, later) => {
      const moved = { moved: [plate("c", "p4")], skipped: [], version: 8 };
      let refuse = () => {};
      const { posts } = serve({
        answer: () => {
          if (posts.length > 1)
            return isLost ? Promise.reject(new TypeError("network")) : json(moved);
          const refusal = {
            title: "Not Found",
            code: "printer_unknown",
            detail: "No such printer.",
          };
          return new Promise(
            (done) => (refuse = () => done(json({ ...refusal, status: 404 }, 404))),
          );
        },
      });
      await moveToCoreOne2("c");
      await waitFor(() => expect(posts).toHaveLength(1));
      fireEvent.keyDown(screen.getByRole("dialog"), { key: "Escape" });
      await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
      fireEvent.click(screen.getByRole("button", { name: "Move to printer…" }));
      fireEvent.click(await screen.findByRole("button", { name: "Core One 3" }));
      await waitFor(() => expect(posts).toHaveLength(2));
      await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
      await act(async () => refuse());
      const refused = await screen.findByText(
        "The core refused to move c.gcode to Core One 2: No such printer.",
      );
      expect(noticeTexts()).toEqual([...later, refused.textContent]);
    },
  );

  it.each([
    [
      "refused",
      () => json({ title: "Q", code: "version_changed", status: 409, type: "conflict" }, 409),
      (file: string) =>
        `The core refused to move ${file} to Core One 2, because the queue changed since it was loaded. Reload the queue and try again.`,
    ],
    [
      "lost",
      () => Promise.reject(new TypeError("network")),
      (file: string) => expect.stringContaining(`${file} may have moved to Core One 2.`),
    ],
  ])("keeps a notice for each Move to one printer when both are %s", async (_, answer, text) => {
    const held: (() => void)[] = [];
    const { posts } = serve({
      answer: () =>
        new Promise((done, fail) =>
          held.push(() => void Promise.resolve().then(answer).then(done, fail)),
        ),
    });
    await moveToCoreOne2("c");
    await waitFor(() => expect(posts).toHaveLength(1));
    fireEvent.keyDown(screen.getByRole("dialog"), { key: "Escape" });
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    fireEvent.click(screen.getByRole("button", { name: "Clear selection" }));
    fireEvent.click(screen.getByRole("checkbox", { name: "Select b.gcode" }));
    await moveToCoreOne2("a");
    await waitFor(() => expect(posts).toHaveLength(2));
    await act(async () => held[1]!());
    await screen.findByText(/b\.gcode/, { selector: ".pp-queue-notice p" });
    await act(async () => held[0]!());
    await waitFor(() =>
      expect(noticeTexts()).toEqual([text("a.gcode and b.gcode"), text("c.gcode")]),
    );
  });

  it("tells one try from another when the same Move was sent twice", async () => {
    let lose = () => {};
    const { posts } = serve({
      answer: () =>
        posts.length === 1
          ? new Promise((_, fail) => (lose = () => fail(new TypeError("network"))))
          : json({ title: "Q", code: "version_changed", status: 409, type: "conflict" }, 409),
    });
    await moveToCoreOne2("c");
    await waitFor(() => expect(posts).toHaveLength(1));
    fireEvent.keyDown(screen.getByRole("dialog"), { key: "Escape" });
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    fireEvent.click(screen.getByRole("button", { name: "Move to printer…" }));
    fireEvent.click(await screen.findByRole("button", { name: "Core One 2" }));
    await screen.findByText(/^The core refused to move c\.gcode/);
    await act(async () => lose());
    // The first try can have moved it, so nothing here says that it did not move.
    await waitFor(() =>
      expect(noticeTexts()).toEqual([
        expect.stringMatching(/^The core refused to move c\.gcode to Core One 2, because/),
        expect.stringMatching(/c\.gcode may have moved to Core One 2\./),
      ]),
    );
  });
});

describe("reorder", () => {
  it("moves the focused row with Alt+Down and Alt+Home, and focus follows it", async () => {
    motion(false);
    const { posts } = serve();
    await within(await grid()).findByText("a.gcode");
    rowOf("a").focus();
    fireEvent.keyDown(rowOf("a"), { key: "ArrowDown", altKey: true });
    await waitFor(() => expect(order()).toEqual(["b.gcode", "a.gcode", "c.gcode", "d.gcode"]));
    expect(posts[0]).toEqual({
      path: `${QUEUE}/items/a/position`,
      body: { expected_version: 7, position: 1 },
    });
    await waitFor(() => expect(document.activeElement).toBe(rowOf("a")));
    expect(rowOf("a").hasAttribute("data-moved")).toBe(true);
    expect(announced()).toContain("Moved a.gcode down to 2 of 3 in Core One 1's queue.");

    fireEvent.keyDown(rowOf("c"), { key: "Home", altKey: true });
    await waitFor(() => expect(order()[0]).toBe("c.gcode"));
    expect(posts[1]?.body).toEqual({ expected_version: 8, to_top: true });
    await waitFor(() => expect(document.activeElement).toBe(rowOf("c")));
    expect(announced()).toContain("Moved c.gcode to the top of Core One 1's queue.");

    fireEvent.keyDown(rowOf("c"), { key: "ArrowUp", altKey: true });
    expect(announced()).toContain("c.gcode is already first in Core One 1's queue.");
    expect(posts).toHaveLength(2);
  });

  it("names the plate and its queue when the core refuses a reorder", async () => {
    serve({
      answer: () => json({ title: "Q", detail: "Busy.", status: 409, type: "conflict" }, 409),
    });
    await within(await grid()).findByText("a.gcode");
    fireEvent.keyDown(rowOf("a"), { key: "ArrowDown", altKey: true });
    expect(
      await screen.findByText("The core refused to move a.gcode in Core One 1's queue: Busy."),
    ).toBeTruthy();
  });

  it("offers Move up, Move down and Move to top buttons, and skips the highlight for reduced motion", async () => {
    motion(true);
    const { posts } = serve();
    await within(await grid()).findByText("b.gcode");
    fireEvent.click(screen.getByRole("button", { name: "Move up: b.gcode" }));
    await waitFor(() => expect(order().slice(0, 2)).toEqual(["b.gcode", "a.gcode"]));
    expect(posts[0]?.body).toEqual({ expected_version: 7, position: 0 });
    await waitFor(() => expect(document.activeElement).toBe(rowOf("b")));
    expect(rowOf("b").hasAttribute("data-moved")).toBe(false);
    expect(screen.queryByRole("button", { name: /Move up: d\.gcode/ })).toBeNull();
  });
});

it.each([
  [["a"], "a.gcode"],
  [["a", "b"], "a.gcode and b.gcode"],
  [["a", "b", "c"], "a.gcode, b.gcode and 1 more plate"],
  [["a", "b", "c", "d"], "a.gcode, b.gcode and 2 more plates"],
])("names %j as %s", (ids, words) => {
  expect(fileNames(ids.map((id) => plate(id, "p1")))).toBe(words);
});

it("windows a 500-row queue against the page scroll and passes axe with a selection", async () => {
  const items = Array.from({ length: 500 }, (_, i) =>
    plate(`q${String(i).padStart(3, "0")}`, "p1"),
  );
  serve({ items });
  const table = await grid();
  await within(table).findByText("q000.gcode");
  expect(table.getAttribute("aria-rowcount")).toBe("501");
  const body = table.querySelector("tbody")!;
  expect(body.hasAttribute("data-virtualized")).toBe(true);
  const rendered = within(table).getAllByRole("row").length - 1;
  expect(rendered).toBeGreaterThan(0);
  expect(rendered).toBeLessThan(100);
  expect(table.closest("[style*='overflow']")).toBeNull();

  act(() => rowOf("q000").focus());
  fireEvent.keyDown(rowOf("q000"), { key: "a", ctrlKey: true });
  expect(screen.getByText("500 selected")).toBeTruthy();
  const last = within(table).getAllByRole("row").at(-1)!;
  expect(Number(last.getAttribute("aria-rowindex"))).toBeLessThan(501);
  expect(await queueAxe()).toEqual([]);
});

describe("GRE-2237 follow-ups", () => {
  const gate = () => {
    let open = () => {};
    let held = new Promise<void>((resolve) => (open = resolve));
    return {
      hold: () => held,
      release: () => {
        open();
        held = Promise.resolve();
      },
    };
  };

  it.each([
    ["ArrowUp", ["a.gcode", "c.gcode", "b.gcode", "d.gcode"]],
    ["Home", ["c.gcode", "a.gcode", "b.gcode", "d.gcode"]],
  ])("keeps focus on the row after a held reread for Alt+%s", async (key, after) => {
    const { hold, release } = gate();
    const { posts } = serve({ hold });
    await within(await grid()).findByText("c.gcode");
    rowOf("c").focus();
    fireEvent.keyDown(rowOf("c"), { key, altKey: true });
    await waitFor(() => expect(posts).toHaveLength(1));
    const focus = vi.spyOn(HTMLElement.prototype, "focus");
    // Opening the Kit menu re-renders the queue with its old order while the reread is held.
    const filters = within(screen.getByRole("group", { name: "Queue filters" }));
    fireEvent.click(filters.getByRole("button", { name: /^Kit/ }));
    await act(async () => new Promise((resolve) => setTimeout(resolve, 20)));
    fireEvent.keyDown(await screen.findByRole("menu", { name: "Kit" }), { key: "Escape" });
    focus.mockClear();
    // The row is not refocused while the old order is still on screen.
    expect(focus.mock.contexts).not.toContain(rowOf("c"));
    await act(async () => release());
    await waitFor(() => expect(order()).toEqual(after));
    await waitFor(() => expect(document.activeElement).toBe(rowOf("c")));
    expect(focus).toHaveBeenCalled();
    focus.mockRestore();
  });

  it("handles row shortcuts from a focused checkbox, and ignores a held Space", async () => {
    const { posts } = serve();
    const box = await screen.findByRole("checkbox", { name: "Select a.gcode" });
    box.focus();
    fireEvent.click(box);
    fireEvent.keyDown(box, { key: "ArrowDown", shiftKey: true });
    expect(screen.getByText("2 selected")).toBeTruthy();
    expect(document.activeElement).toBe(rowOf("b"));
    const boxB = screen.getByRole("checkbox", { name: "Select b.gcode" });
    fireEvent.keyDown(boxB, { key: "Escape" });
    expect(screen.queryByText(/selected$/)).toBeNull();
    fireEvent.keyDown(boxB, { key: "a", ctrlKey: true });
    expect(screen.getByText("3 selected")).toBeTruthy();
    fireEvent.keyDown(boxB, { key: "ArrowDown", altKey: true });
    await waitFor(() => expect(posts[0]?.path).toBe(`${QUEUE}/items/b/position`));
    fireEvent.keyDown(rowOf("a"), { key: "Escape" });
    fireEvent.keyDown(rowOf("a"), { key: " ", repeat: true });
    expect(rowOf("a").getAttribute("aria-selected")).toBe("false");
  });

  it("prunes a selection a filter hides, and drops the anchor on Esc", async () => {
    serve({ items: [plate("a", "p1"), plate("b", "p2"), plate("c", "p1"), plate("d", "p1")] });
    fireEvent.click(await screen.findByRole("checkbox", { name: "Select b.gcode" }));
    const filters = within(screen.getByRole("group", { name: "Queue filters" }));
    fireEvent.click(filters.getByRole("button", { name: /^Printer/ }));
    fireEvent.click(await screen.findByRole("menuitemradio", { name: /Core One 1/ }));
    await waitFor(() => expect(screen.queryByText("b.gcode")).toBeNull());
    expect(screen.queryByRole("group", { name: "Selected plates" })).toBeNull();
    fireEvent.keyDown(rowOf("a"), { key: "Escape" });
    expect(announced()).not.toContain("Selection cleared.");
    // The pruned anchor (b) no longer bounds a range: Shift+Down selects from a.
    fireEvent.keyDown(rowOf("a"), { key: "ArrowDown", shiftKey: true });
    expect(screen.getByText("2 selected")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Clear filters" }));
    await screen.findByText("b.gcode");
    expect(rowOf("b").getAttribute("aria-selected")).toBe("false");

    fireEvent.keyDown(rowOf("c"), { key: "Escape" });
    expect(announced()).toContain("Selection cleared.");
    fireEvent.keyDown(rowOf("d"), { key: "ArrowUp", shiftKey: true });
    expect(screen.getByText("2 selected")).toBeTruthy();
    expect(rowOf("a").getAttribute("aria-selected")).toBe("false");
  });

  it("closes the picker when its plates leave the queue, and refocuses the grid after a move", async () => {
    const answer = () => json({ moved: [plate("a", "p2")], skipped: [], version: 8 });
    const { setQueue, queryClient } = serve({ answer });
    await moveToCoreOne2("a");
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    await waitFor(() => expect(document.activeElement?.tagName).toBe("TR"));

    fireEvent.click(screen.getByRole("checkbox", { name: "Select b.gcode" }));
    fireEvent.click(screen.getByRole("button", { name: "Move to printer…" }));
    await screen.findByRole("dialog", { name: "Move 1 plate to a printer" });
    setQueue([plate("b", "p1", "sending")], 9);
    await act(async () => queryClient.invalidateQueries({ queryKey: ["core", "send-queue"] }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(screen.queryByText(/Move 0 plates/)).toBeNull();
  });

  it("mounts an off-screen neighbour before focusing it, and releases it after blur", async () => {
    const items = Array.from({ length: 300 }, (_, i) =>
      plate(`r${String(i).padStart(3, "0")}`, "p1"),
    );
    serve({ items });
    const table = await grid();
    await within(table).findByText("r000.gcode");
    const rendered = within(table).getAllByRole("row").slice(1);
    const last = rendered.at(-1)!;
    const index = Number(last.getAttribute("aria-rowindex")) - 2;
    const next = `r${String(index + 1).padStart(3, "0")}.gcode`;
    expect(within(table).queryByText(next)).toBeNull();
    act(() => last.focus());
    fireEvent.keyDown(last, { key: "ArrowDown" });
    await waitFor(() => expect(document.activeElement?.textContent).toContain(next));
    fireEvent.keyDown(document.activeElement!, { key: "ArrowUp" });
    expect(document.activeElement).toBe(last);
    await waitFor(() => expect(within(table).queryByText(next)).toBeNull());
  });
});

describe("GRE-2236 queue Undo and Re-queue", () => {
  const bar = () => screen.getByRole("group", { name: "Queue changes" });
  const undoSaid = () => within(bar()).getByRole("status").textContent;
  const problem = (status: number, code: string) =>
    Response.json(
      { type: "urn:print-partner:problem:conflict", title: "Conflict", status, code, detail: code },
      { status, headers: { "content-type": "application/problem+json" } },
    );

  it("undoes a bulk move with Ctrl+Z and says so once", async () => {
    const { posts } = serve({
      answer: ({ path }) =>
        path === `${QUEUE}/move`
          ? json({ moved: [plate("a", "p2")], skipped: [], version: 8, undo_token: "tok-move" })
          : path === `${QUEUE}/undo`
            ? json({ items: [plate("a", "p1")], version: 9 })
            : undefined,
    });
    await moveToCoreOne2("a");
    await waitFor(() =>
      expect(within(bar()).getByText(/Last change: Moved 1 plate to Core One 2/)).toBeTruthy(),
    );
    expect(within(bar()).getByRole("button", { name: "Undo" })).toBeTruthy();
    fireEvent.keyDown(document.body, { key: "z", ctrlKey: true });
    await waitFor(() => expect(undoSaid()).toBe("Undone: Moved 1 plate to Core One 2"));
    expect(posts.at(-1)).toEqual({ path: `${QUEUE}/undo`, body: { undo_token: "tok-move" } });
    expect(within(bar()).queryByRole("button", { name: "Undo" })).toBeNull();
    fireEvent.keyDown(document.body, { key: "z", ctrlKey: true });
    expect(posts.filter((p) => p.path === `${QUEUE}/undo`)).toHaveLength(1);
  });

  it.each([false, true])(
    "re-queues an ended plate with Q, shows the chip (reduced motion %s), leaves the bed, and Undo takes it back",
    async (reduce) => {
      motion(reduce);
      const { posts } = serve({
        items: [plate("a", "p1"), { ...plate("f", "p1", "error"), unit_count: 3 }],
      });
      await within(await grid()).findByText("f.gcode");
      act(() => rowOf("f").focus());
      fireEvent.keyDown(rowOf("f"), { key: "q" });
      const said = "f.gcode re-queued on Core One 1 · 3 units. Undo with Ctrl+Z.";
      await waitFor(() => expect(screen.getAllByText(said)).toHaveLength(1));
      const chip = screen.getByText("f.gcode", { selector: ".pp-travel-chip" });
      expect(chip.getAttribute("data-kind")).toBe("requeue");
      expect(chip.getAttribute("data-motion")).toBe(reduce ? "reduced" : "full");
      const copies = () => order().filter((name) => name === "f.gcode").length;
      await waitFor(() => expect(copies()).toBe(2));
      expect(posts.map((p) => p.path)).toEqual([`${QUEUE}/items/f/requeue`]);
      expect(posts[0]?.body).toEqual({ expected_version: 7 });
      expect(await queueAxe()).toEqual([]);
      fireEvent.click(within(bar()).getByRole("button", { name: "Undo" }));
      await waitFor(() => expect(undoSaid()).toBe("Undone: Re-queued f.gcode on Core One 1"));
      await waitFor(() => expect(copies()).toBe(1));
      expect(posts.map((p) => p.path)).toEqual([`${QUEUE}/items/f/requeue`, `${QUEUE}/undo`]);
    },
  );

  it.each([
    ["re-queue", { item: plate("d2", "p1"), version: 8, undo_token: "tok-late" }],
    ["Move that moved nothing", { moved: [], skipped: [], version: 7, undo_token: null }],
  ])("keeps a newer reorder's Undo when the answer to a %s arrives late", async (what, late) => {
    let deliver = () => {};
    const { posts, setQueue, queryClient } = serve({
      answer: ({ path }) =>
        path.endsWith("/requeue") || path === `${QUEUE}/move`
          ? new Promise((done) => (deliver = () => done(json(late))))
          : undefined,
    });
    await grid();
    if (what === "re-queue") {
      fireEvent.click(await screen.findByRole("button", { name: "Re-queue: d.gcode" }));
      await waitFor(() => expect(posts).toHaveLength(1));
      const items = ["a", "b", "c", "d2"].map((id) => plate(id, "p1"));
      setQueue(items, 8);
      await act(() => queryClient.invalidateQueries({ queryKey: ["core", "send-queue"] }));
      await waitFor(() => expect(order()).toContain("d2.gcode"));
    } else {
      await moveToCoreOne2("a");
      await waitFor(() => expect(posts).toHaveLength(1));
      fireEvent.keyDown(screen.getByRole("dialog"), { key: "Escape" });
      await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    }
    act(() => rowOf("b").focus());
    fireEvent.keyDown(rowOf("b"), { key: "ArrowUp", altKey: true });
    await within(bar()).findByText(/^Last change: Moved b\.gcode up/);
    await act(async () => deliver());
    await waitFor(() => expect(queryClient.isMutating()).toBe(0));
    expect(within(bar()).getByText(/^Last change: Moved b\.gcode up/)).toBeTruthy();
    expect(document.querySelector(".pp-travel-chip")).toBeNull();
    fireEvent.keyDown(document.body, { key: "z", ctrlKey: true });
    await waitFor(() => expect(undoSaid()).toMatch(/^Undone: Moved b\.gcode up/));
    expect(posts.at(-1)?.body).toEqual({ undo_token: "tok-2" });
  });

  it("offers the last change's Undo once the queue is empty, and while it loads again", async () => {
    let letGo = () => {};
    const { posts, setQueue, queryClient } = serve({
      hold: () => new Promise((done) => (letGo = done)),
    });
    fireEvent.click(await screen.findByRole("button", { name: "Re-queue: d.gcode" }));
    await within(bar()).findByText("Last change: Re-queued d.gcode on Core One 1");
    setQueue([], 8);
    act(() => letGo());
    await screen.findByText("No sends in the queue.");
    expect(within(bar()).getByRole("button", { name: "Undo" })).toBeTruthy();
    act(() => void queryClient.resetQueries({ queryKey: ["core", "send-queue"] }));
    await waitFor(() => expect(screen.queryByText("No sends in the queue.")).toBeNull());
    expect(screen.queryByRole("grid", { name: "Send queue" })).toBeNull();
    fireEvent.click(within(bar()).getByRole("button", { name: "Undo" }));
    await waitFor(() => expect(posts.at(-1)?.path).toBe(`${QUEUE}/undo`));
    expect(posts.at(-1)?.body).toEqual({ undo_token: "tok-1" });
  });

  it("shows a Build's new next action when its first read started before the Undo landed", async () => {
    let land: (() => void) | undefined;
    const { fetchMock, posts, queryClient, router } = serve({
      answer: ({ path }) =>
        path === `${QUEUE}/undo`
          ? new Promise((done) => (land = () => done(json({ items: [], version: 9 }))))
          : undefined,
    });
    const overview = overviewOf(fetchMock.getMockImplementation()!);
    fetchMock.mockImplementation(overview.fetchMock);
    await grid();
    fireEvent.click(await requeueD());
    await within(bar()).findByText("Last change: Re-queued d.gcode on Core One 1");
    fireEvent.click(within(bar()).getByRole("button", { name: "Undo" }));
    await waitFor(() => expect(land).toBeTruthy());
    await act(() => router.navigate("/builds/2"));
    await waitFor(() => expect(overview.asked()).toBe(true));
    overview.write();
    await act(async () => land!());
    await waitFor(() => expect(queryClient.isMutating()).toBe(0));
    await act(() => new Promise((done) => setTimeout(done, 50)));
    overview.answerOld();
    expect(await screen.findByText("New step")).toBeTruthy();
    expect(screen.queryByText("Old step")).toBeNull();
    expect(posts).toHaveLength(2);
  });

  it("shows the Undo in a Farm log whose first read started before it landed", async () => {
    let land: (() => void) | undefined;
    let answerOld: (() => void) | undefined;
    let done = false;
    const { fetchMock, queryClient, router } = serve({
      answer: ({ path }) =>
        path === `${QUEUE}/undo`
          ? new Promise((answer) => (land = () => answer(json({ items: [], version: 9 }))))
          : undefined,
    });
    const inner = fetchMock.getMockImplementation()!;
    const log = () =>
      json({
        entries: done
          ? [
              {
                id: "queue_undo:9",
                kind: "queue_undo",
                at: "2026-11-05T10:50:00.000Z",
                summary: "Undid: a re-queue",
                build_ids: [],
                printer_ids: [],
                units_confirmed: null,
                units_rejected: null,
                undoes: null,
                send_state: null,
                undo_token: null,
                undo: { undoable: false, reason: "undo_entry", detail: null },
              },
            ]
          : [],
        next_cursor: null,
      });
    fetchMock.mockImplementation((path, init) => {
      if (path !== "/api/v2/farm-log") return inner(path, init);
      const answer = log();
      if (done) return Promise.resolve(answer);
      return new Promise((land) => (answerOld = () => land(answer)));
    });
    await grid();
    fireEvent.click(await requeueD());
    await within(bar()).findByText("Last change: Re-queued d.gcode on Core One 1");
    fireEvent.click(within(bar()).getByRole("button", { name: "Undo" }));
    await waitFor(() => expect(land).toBeTruthy());
    await act(() => router.navigate("/farm/log"));
    await waitFor(() => expect(answerOld).toBeTruthy());
    done = true;
    await act(async () => land!());
    await waitFor(() => expect(queryClient.isMutating()).toBe(0));
    await act(() => new Promise((next) => setTimeout(next, 50)));
    answerOld!();
    expect(await screen.findByText("Undid: a re-queue")).toBeTruthy();
  });

  it("offers no Undo for a re-queue answered after a Move that moved nothing", async () => {
    let deliver = () => {};
    const requeued = { item: plate("d2", "p1"), version: 8, undo_token: "tok-late" };
    const { posts, setQueue, queryClient } = serve({
      answer: ({ path }) =>
        path.endsWith("/requeue")
          ? new Promise((done) => (deliver = () => done(json(requeued))))
          : json({ moved: [], skipped: [], version: 8, undo_token: null }),
    });
    fireEvent.click(await screen.findByRole("button", { name: "Re-queue: d.gcode" }));
    await waitFor(() => expect(posts).toHaveLength(1));
    setQueue([plate("a", "p1"), plate("d2", "p1")], 8);
    await act(() => queryClient.invalidateQueries({ queryKey: ["core", "send-queue"] }));
    await moveToCoreOne2("a");
    await waitFor(() => expect(posts).toHaveLength(2));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    await act(async () => deliver());
    await waitFor(() => expect(queryClient.isMutating()).toBe(0));
    expect(document.querySelector(".pp-travel-chip")).toBeNull();
    expect(within(bar()).queryByRole("button", { name: "Undo" })).toBeNull();
  });

  const WRITES: [string, () => Promise<void>][] = [
    [
      "Move",
      async () => {
        await moveToCoreOne2("b");
      },
    ],
    ["Reorder", async () => void fireEvent.keyDown(rowOf("b"), { key: "ArrowUp", altKey: true })],
    ["Re-queue", async () => void fireEvent.click(await requeueD())],
  ];
  const requeueD = () => screen.findByRole("button", { name: "Re-queue: d.gcode" });
  const pressUndo = async () => {
    const button = within(bar()).queryByRole("button", { name: "Undo" });
    if (button) fireEvent.click(button, { detail: 0 });
    fireEvent.keyDown(document.body, { key: "z", ctrlKey: true });
    await act(() => new Promise((settled) => setTimeout(settled, 20)));
  };
  /** Moves c up, then holds the answer to the next change. */
  const secondChange = async (write: () => Promise<void>) => {
    let answer = (_: Response | Promise<Response>) => {};
    const core = serve({
      answer: ({ path }) =>
        core.posts.length === 2 && path !== `${QUEUE}/undo`
          ? new Promise((done) => (answer = done))
          : undefined,
    });
    await grid();
    fireEvent.keyDown(rowOf("c"), { key: "ArrowUp", altKey: true });
    await within(bar()).findByText(/^Last change: Moved c\.gcode up/);
    // The next change names the version that the queue was read at.
    await waitFor(() => expect(order().slice(0, 3)).toEqual(["a.gcode", "c.gcode", "b.gcode"]));
    await write();
    await waitFor(() => expect(core.posts).toHaveLength(2));
    return {
      ...core,
      answer: (end: Response | Promise<Response>) => act(async () => answer(end)),
      undos: () => core.posts.filter((post) => post.path === `${QUEUE}/undo`),
      closePicker: async () => {
        const picker = screen.queryByRole("dialog");
        if (picker) fireEvent.keyDown(picker, { key: "Escape" });
        await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
      },
    };
  };

  describe.each(WRITES)("a %s after another change", (_name, write) => {
    it("lets nothing be undone while it has no answer", async () => {
      const { undos, closePicker } = await secondChange(write);
      await closePicker();
      await pressUndo();
      expect(undos()).toEqual([]);
    });

    it.each([
      [
        "is lost",
        () => Promise.reject(new TypeError("network")),
        "The core's answer did not arrive",
      ],
      ["is a 503", () => problem(503, "unavailable"), "The core could not confirm the change"],
    ])("undoes no earlier change when its answer %s, and reads the queue", async (_, end, why) => {
      const { undos, closePicker, reads, answer } = await secondChange(write);
      const before = reads();
      await answer(end());
      const { textContent } = await screen.findByText(/may have (been re-queued|moved)/);
      expect(textContent).toMatch(
        new RegExp(`^${why}, so .*Check the queue before you try again\\.`),
      );
      await waitFor(() => expect(reads()).toBeGreaterThan(before));
      await closePicker();
      expect(within(bar()).queryByText(/^Last change:/)).toBeNull();
      await pressUndo();
      expect(undos()).toEqual([]);
    });

    it("still undoes the earlier change when the core refuses it", async () => {
      const { undos, closePicker, answer, queryClient } = await secondChange(write);
      await answer(problem(409, "not_queued"));
      await waitFor(() => expect(queryClient.isMutating()).toBe(0));
      await closePicker();
      await pressUndo();
      expect(undos().map((post) => post.body)).toEqual([{ undo_token: "tok-1" }]);
    });
  });

  it.each([
    ["it stays unanswered", undefined],
    ["its answer is lost then", () => Promise.reject(new TypeError("network"))],
  ])(
    "undoes a reorder made at a later version than an unanswered Re-queue, when %s",
    async (_, end) => {
      let answer = (_: Response | Promise<Response>) => {};
      const { posts } = serve({
        answer: ({ path }) =>
          path.endsWith("/requeue") ? new Promise((done) => (answer = done)) : undefined,
      });
      fireEvent.click(await requeueD());
      await waitFor(() => expect(posts).toHaveLength(1));
      fireEvent.keyDown(rowOf("b"), { key: "ArrowUp", altKey: true });
      await within(bar()).findByText(/^Last change: Moved b\.gcode up/);
      if (end) {
        await act(async () => answer(end()));
        await screen.findByText(/may have been re-queued/);
      }
      await pressUndo();
      expect(posts.slice(2).map((post) => post.body)).toEqual([{ undo_token: "tok-2" }]);
    },
  );

  it.each([
    ["its queue is emptied", [plate("a", "p1")], [plate("a", "p2")]],
    [
      "other plates stay",
      [plate("a", "p1"), plate("b", "p1")],
      [plate("a", "p2"), plate("b", "p1")],
    ],
  ])(
    "says a lost Move may have landed with one printer in view, when %s",
    async (_, items, after) => {
      const { setQueue } = serve({
        items: [...items, plate("z", "p2")],
        answer: () => {
          setQueue([...after, plate("z", "p2")], 8);
          return Promise.reject(new TypeError("network"));
        },
      });
      await grid();
      const filters = within(screen.getByRole("group", { name: "Queue filters" }));
      fireEvent.click(filters.getByRole("button", { name: /^Printer/ }));
      fireEvent.click(await screen.findByRole("menuitemradio", { name: /Core One 1/ }));
      await waitFor(() => expect(screen.queryByText("z.gcode")).toBeNull());
      await moveToCoreOne2("a");
      await waitFor(() => expect(screen.queryByText("a.gcode")).toBeNull());
      await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
      expect(screen.getByRole("alert").textContent).toMatch(
        /so a\.gcode may have moved to Core One 2\./,
      );
      await waitFor(() =>
        expect(document.activeElement).toBe(screen.getByRole("button", { name: "Reload queue" })),
      );
    },
  );

  it("offers the Undo of each change before the queue has been read again", async () => {
    const { posts } = serve({
      hold: () => new Promise(() => {}),
      answer: ({ path }) =>
        path === `${QUEUE}/move`
          ? json({ moved: [plate("a", "p2")], skipped: [], version: 8, undo_token: "tok-move" })
          : undefined,
    });
    await moveToCoreOne2("a");
    await within(bar()).findByText("Last change: Moved 1 plate to Core One 2");
    fireEvent.keyDown(screen.getByRole("dialog"), { key: "Escape" });
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    fireEvent.keyDown(document.body, { key: "z", ctrlKey: true });
    await waitFor(() => expect(posts.at(-1)?.body).toEqual({ undo_token: "tok-move" }));
  });

  it.each([true, false])(
    "leaves the next selection alone when a closed Move's queue read ends, undone: %s",
    async (undone) => {
      let read = () => {};
      const { posts } = serve({
        hold: () => new Promise<void>((done) => (read = done)),
        answer: ({ path }) =>
          path === `${QUEUE}/move`
            ? json({ moved: [plate("a", "p2")], skipped: [], version: 8, undo_token: "tok-move" })
            : path === `${QUEUE}/undo`
              ? json({ items: [plate("a", "p1"), plate("b", "p1")], version: 9 })
              : undefined,
      });
      await moveToCoreOne2("a");
      await within(bar()).findByText("Last change: Moved 1 plate to Core One 2");
      fireEvent.keyDown(screen.getByRole("dialog"), { key: "Escape" });
      await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
      if (undone) {
        fireEvent.keyDown(document.body, { key: "z", ctrlKey: true });
        await within(bar()).findByText("Undone: Moved 1 plate to Core One 2");
      }
      expect(posts).toHaveLength(undone ? 2 : 1);
      const next = screen.getByRole<HTMLInputElement>("checkbox", { name: "Select b.gcode" });
      next.focus();
      fireEvent.click(next);
      await act(async () => {
        read();
        await new Promise((done) => setTimeout(done, 50));
      });
      expect(next.checked).toBe(true);
      expect(document.activeElement).toBe(next);
      const words = "Moved 1 plate to Core One 2.";
      if (undone) expect(announced()).not.toContain(words);
      else expect(announced()).toContain(words);
    },
  );

  it("offers no Undo once the queue shown is newer, and moves its focus to the grid", async () => {
    const { posts, setQueue, queryClient } = serve();
    await grid();
    fireEvent.keyDown(rowOf("b"), { key: "ArrowUp", altKey: true });
    await within(bar()).findByText(/^Last change:/);
    await waitFor(() => expect(document.activeElement).toBe(rowOf("b")));
    act(() => within(bar()).getByRole("button", { name: "Undo" }).focus());
    // Another window changed the queue.
    setQueue([plate("c", "p1"), plate("a", "p1")], 9);
    await act(() => queryClient.invalidateQueries({ queryKey: ["core", "send-queue"] }));
    await waitFor(() => expect(within(bar()).queryByText(/^Last change:/)).toBeNull());
    await waitFor(() => expect(document.activeElement?.tagName).toBe("TR"));
    await pressUndo();
    expect(posts).toHaveLength(1);
  });

  it("says why an undo or a re-queue was refused, and rereads the queue", async () => {
    const { posts, reads } = serve({
      items: [plate("a", "p1"), plate("f", "p1", "done")],
      answer: ({ path }) =>
        path.endsWith("/requeue")
          ? posts.length === 1
            ? problem(409, "staged_file_missing")
            : json({ item: plate("f2", "p1"), version: 8, undo_token: "tok-r" })
          : path === `${QUEUE}/undo`
            ? problem(409, "version_changed")
            : undefined,
    });
    fireEvent.click(await screen.findByRole("button", { name: "Re-queue: f.gcode" }));
    expect((await screen.findByText(/Could not re-queue f\.gcode/)).textContent).toBe(
      "Could not re-queue f.gcode: its file was deleted after the send. Export it again from the Build.",
    );
    fireEvent.click(screen.getByRole("button", { name: "Re-queue: f.gcode" }));
    await within(bar()).findByRole("button", { name: "Undo" });
    const before = reads();
    fireEvent.keyDown(document.body, { key: "z", metaKey: true });
    expect((await within(bar()).findByRole("alert")).textContent).toContain(
      "the queue changed after that change, so nothing was undone",
    );
    await waitFor(() => expect(reads()).toBeGreaterThan(before));
  });

  it("re-queues with unmodified Q from the Re-queue button, once per press or double click", async () => {
    const { posts } = serve({
      items: [plate("a", "p1"), plate("f", "p1", "error"), plate("g", "p1", "done")],
    });
    const f = await screen.findByRole("button", { name: "Re-queue: f.gcode" });
    act(() => f.focus());
    fireEvent.keyDown(f, { key: "q", repeat: true });
    fireEvent.keyDown(f, { key: "Q", shiftKey: true });
    await act(async () => {});
    expect(posts).toEqual([]);
    fireEvent.keyDown(f, { key: "q" });
    await waitFor(() => expect(posts.map((p) => p.path)).toEqual([`${QUEUE}/items/f/requeue`]));
    await within(bar()).findByText(/Last change: Re-queued f\.gcode/);
    const g = screen.getByRole("button", { name: "Re-queue: g.gcode" });
    const again = () => posts.filter((p) => p.path.endsWith("/g/requeue"));
    fireEvent.click(g, { detail: 1 });
    await within(bar()).findByText(/Last change: Re-queued g\.gcode/);
    fireEvent.click(g, { detail: 2 });
    fireEvent.click(within(bar()).getByRole("button", { name: "Undo" }), { detail: 2 });
    await act(async () => {});
    expect(posts.map((p) => p.path).slice(1)).toEqual([`${QUEUE}/items/g/requeue`]);
    fireEvent.click(g, { detail: 1 });
    await waitFor(() => expect(again()).toHaveLength(2));
    await waitFor(() => expect(g.getAttribute("aria-disabled")).toBeNull());
    fireEvent.keyDown(document.body, { key: "z", ctrlKey: true, repeat: true });
    await act(async () => {});
    expect(posts.filter((p) => p.path === `${QUEUE}/undo`)).toEqual([]);
    const undoButton = within(bar()).getByRole("button", { name: "Undo" });
    act(() => {
      undoButton.click();
      undoButton.click();
    });
    await waitFor(() => expect(undoSaid()).toBe("Undone: Re-queued g.gcode on Core One 1"));
    expect(posts.filter((p) => p.path === `${QUEUE}/undo`)).toHaveLength(1);
  });

  it("says a repeated Undo again and clears the chip and alerts it made stale", async () => {
    let requeues = 0;
    let undos = 0;
    const { posts } = serve({
      items: [plate("a", "p1"), plate("f", "p1", "error")],
      answer: ({ path }) => {
        if (path.endsWith("/requeue")) {
          requeues += 1;
          if (requeues === 6) return problem(409, "staged_file_missing");
          const item = { ...plate(`f${requeues}`, "p1"), unit_count: 1 };
          return json({ item, version: 7 + posts.length, undo_token: `tok-r${requeues}` });
        }
        if (path !== `${QUEUE}/undo`) return undefined;
        undos += 1;
        return undos === 3
          ? problem(409, "version_changed")
          : json({
              items: [plate("a", "p1"), plate("f", "p1", "error")],
              version: 7 + posts.length,
            });
      },
    });
    const chip = () => document.querySelector(".pp-travel-chip");
    const said: string[] = [];
    const status = within(await screen.findByRole("group", { name: "Queue changes" })).getByRole(
      "status",
    );
    new MutationObserver(() => said.push(status.textContent ?? "")).observe(status, {
      childList: true,
      characterData: true,
      subtree: true,
    });
    const requeueF = async (n: number) => {
      fireEvent.click(await screen.findByRole("button", { name: "Re-queue: f.gcode" }));
      await waitFor(() => expect(posts.filter((p) => p.path.endsWith("/requeue"))).toHaveLength(n));
    };
    const undone = "Undone: Re-queued f.gcode on Core One 1";
    for (const n of [1, 2]) {
      await requeueF(n);
      await waitFor(() => expect(chip()).not.toBeNull());
      fireEvent.click(within(bar()).getByRole("button", { name: "Undo" }));
      await waitFor(() => expect(said.filter((text) => text === undone)).toHaveLength(n));
      expect(chip()).toBeNull();
    }
    await requeueF(3);
    fireEvent.click(within(bar()).getByRole("button", { name: "Undo" }));
    await within(bar()).findByRole("alert");
    await requeueF(4);
    await waitFor(() => expect(within(bar()).queryByRole("alert")).toBeNull());
    await waitFor(() => expect(chip()).not.toBeNull());
    const first = chip();
    await requeueF(5);
    await waitFor(() => expect(chip()).not.toBe(first));
    expect(chip()).not.toBeNull();
    await requeueF(6);
    await screen.findByText(/Could not re-queue f\.gcode/);
    expect(chip()).toBeNull();
  });

  it("announces the same reorder again after its Undo", async () => {
    serve();
    await grid();
    const moved = "Moved a.gcode down to 2 of 3 in Core One 1's queue.";
    const nodes = new Set<Element>();
    for (const n of [1, 2]) {
      fireEvent.keyDown(rowOf("a"), { key: "ArrowDown", altKey: true });
      await waitFor(() => expect(order()[0]).toBe("b.gcode"));
      nodes.add(await screen.findByText(moved));
      expect(nodes.size).toBe(n);
      fireEvent.click(within(bar()).getByRole("button", { name: "Undo" }));
      await waitFor(() => expect(order()[0]).toBe("a.gcode"));
    }
  });

  it("keeps a newer step when an older Undo is refused late", async () => {
    let refuse = () => {};
    const late = new Promise<Response>((resolve) => {
      refuse = () => resolve(problem(409, "version_changed"));
    });
    const { posts, reads } = serve({
      items: [plate("a", "p1"), plate("f", "p1", "error"), plate("g", "p1", "done")],
      answer: ({ path }) => (path === `${QUEUE}/undo` && posts.length === 2 ? late : undefined),
    });
    fireEvent.click(await screen.findByRole("button", { name: "Re-queue: f.gcode" }));
    fireEvent.click(await within(bar()).findByRole("button", { name: "Undo" }));
    await waitFor(() => expect(posts).toHaveLength(2));
    fireEvent.click(screen.getByRole("button", { name: "Re-queue: g.gcode" }));
    const newer = /Last change: Re-queued g\.gcode/;
    await within(bar()).findByText(newer);
    const before = reads();
    await act(async () => refuse());
    await waitFor(() => expect(reads()).toBeGreaterThan(before));
    expect(within(bar()).queryByRole("alert")).toBeNull();
    expect(within(bar()).getByText(newer)).toBeTruthy();
    expect(document.querySelector(".pp-travel-chip")?.textContent).toContain("g.gcode");
    fireEvent.keyDown(document.body, { key: "z", ctrlKey: true });
    await waitFor(() => expect(undoSaid()).toBe("Undone: Re-queued g.gcode on Core One 1"));
  });

  it("returns focus to the grid when the focused Undo button goes, and takes no other focus", async () => {
    serve({ items: [plate("a", "p1"), plate("f", "p1", "error")] });
    const undoButton = async () => {
      fireEvent.click(await screen.findByRole("button", { name: "Re-queue: f.gcode" }));
      return within(bar()).findByRole("button", { name: "Undo" });
    };
    const gone = () =>
      waitFor(() => expect(within(bar()).queryByRole("button", { name: "Undo" })).toBeNull());
    const undo = await undoButton();
    act(() => undo.focus());
    fireEvent.click(undo);
    await gone();
    await waitFor(() => expect(document.activeElement).toBe(rowOf("a")));

    await undoButton();
    const box = screen.getByRole("checkbox", { name: "Select a.gcode" });
    act(() => box.focus());
    fireEvent.keyDown(box, { key: "z", ctrlKey: true });
    await gone();
    expect(document.activeElement).toBe(box);
  });

  it("leaves Ctrl+Z to text fields and open dialogs", async () => {
    const { posts } = serve({ items: [plate("a", "p1"), plate("f", "p1", "error")] });
    fireEvent.click(await screen.findByRole("button", { name: "Re-queue: f.gcode" }));
    await within(bar()).findByRole("button", { name: "Undo" });
    const field = document.createElement("input");
    document.body.append(field);
    fireEvent.keyDown(field, { key: "z", ctrlKey: true });
    fireEvent.click(screen.getAllByRole("button", { name: "f.gcode" })[0]!);
    await screen.findByRole("dialog");
    fireEvent.keyDown(document.body, { key: "z", ctrlKey: true });
    expect(posts.filter((p) => p.path === `${QUEUE}/undo`)).toEqual([]);
    field.remove();
  });
});
