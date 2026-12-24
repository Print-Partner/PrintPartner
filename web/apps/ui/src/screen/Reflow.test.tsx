import type {
  FarmPrinterList,
  ReflowResult,
  ScheduleView,
  SendQueue,
} from "@print-partner/rust-client";
import { onlineManager } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import axe from "axe-core";
import { StrictMode } from "react";
import { createMemoryRouter } from "react-router";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App, createQueryClient } from "../App";
import { routes } from "../routes";
import { DOUBT_POLL_MS } from "./queueUndo";

const QUEUE = "/api/v2/printer-send-queue";
const REFLOW = `${QUEUE}/reflow`;
const json = (body: unknown, status = 200) => Response.json(body, { status });
const problem = (status: number, code: string) =>
  new Response(
    JSON.stringify({ type: "about:blank", title: code, status, detail: code, code, message: code }),
    { status, headers: { "content-type": "application/problem+json" } },
  );

/** The core's answer when it cannot take another request. It carries no code. */
const busyCore = () =>
  new Response(
    JSON.stringify({
      type: "urn:print-partner:problem:overloaded",
      title: "Service Unavailable",
      status: 503,
      detail: "Service temporarily unavailable",
    }),
    { status: 503, headers: { "content-type": "application/problem+json" } },
  );

type Item = SendQueue["items"][number];
const plate = (id: string, printer: string, filename = `${id}.gcode`): Item => ({
  id,
  filename,
  state: "queued",
  profile_id: 25,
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

const HOSTILE = '<img src=x onerror="window.pwned=1">.gcode';
const PRINTERS = [
  ["p1", "Core One 1", "busy"],
  ["p2", "Core One 2", "idle"],
  ["p3", "Trident", "idle"],
] as const;
const state = (kind: "busy" | "idle") =>
  kind === "busy"
    ? ({ execution: "printing", bed_clear: "unknown", display: "printing" } as const)
    : ({ execution: "idle", bed_clear: "clear", display: "ready" } as const);
const printers = PRINTERS.map(([id, name, kind]) => ({
  id,
  name,
  model: "Core One",
  integration: null,
  state: state(kind),
  reason: null,
  last_heard_at: null,
  progress_percent: null,
  loaded_filaments: [],
})) as FarmPrinterList["printers"];

type Block = ScheduleView["printers"][number]["blocks"][number];
const block = (id: string, seconds: number | null, grams: number | null, kind = "queued") =>
  ({
    id,
    kind,
    ordinal: 0,
    filename: `${id}.gcode`,
    build_name: "Voron 2.4",
    color_hex: null,
    estimated_duration_seconds: seconds,
    estimated_end_at: null,
    filament_color_id: null,
    filament_label: null,
    grams,
    grams_basis: null,
    parts: [],
    profile_id: 25,
    progress_percent: null,
    started_at: null,
  }) as Block;
const SCHEDULE: ScheduleView = {
  generated_at: "2026-12-23T07:00:00Z",
  printers: PRINTERS.map(([id, name, kind]) => ({
    printer_id: id,
    printer_name: name,
    state: state(kind),
    loaded_filaments: [],
    blocks:
      id === "p1"
        ? [block("a", 3600, 66), block("b", 7200, 88), block("c", 60, 5), block("d", 60, 5)]
        : id === "p2"
          ? [block("held", 1800, 10, "bed_to_clear")]
          : [],
  })) as ScheduleView["printers"],
};

const move = (id: string, to: string, filename = `${id}.gcode`) => ({
  item_id: id,
  build_id: 25,
  filename,
  from_printer_id: "p1",
  to_printer_id: to,
  reason: `${id} fits: same profile, filament loaded`,
});
const skip = (id: string, code: "spool_too_light" | "nozzle_mismatch") => ({
  item_id: id,
  build_id: 25,
  filename: `${id}.gcode`,
  reason_code: code,
  reason: `No printer can take this file: 1 ${code}`,
});
const PREVIEW: Extract<ReflowResult, { mode: "preview" }> = {
  mode: "preview",
  preview_id: "pv-1",
  queue_version: 7,
  moves: [move("a", "p2", HOSTILE), move("b", "p3")],
  skipped: [skip("c", "spool_too_light"), skip("d", "nozzle_mismatch")],
};

type Call = { path: string; body: Record<string, unknown> };

function serve({
  path = "/farm",
  preview = PREVIEW,
  schedule = () => json(SCHEDULE),
  planned,
  apply,
  reread,
  firstRead,
  strict = false,
}: {
  path?: string;
  preview?: typeof PREVIEW;
  schedule?: () => Response | Promise<Response>;
  /** Holds each preview's answer. */
  planned?: () => Promise<void> | undefined;
  apply?: () => Response | Promise<Response | undefined> | undefined;
  /** Answers queue reads after an Apply was sent, in place of the queue. */
  reread?: () => Response | Promise<Response>;
  /** Holds the first queue read, which answers with the queue as it was when it was asked. */
  firstRead?: Promise<void>;
  strict?: boolean;
} = {}) {
  const before = [plate("a", "p1", HOSTILE), ...["b", "c", "d"].map((id) => plate(id, "p1"))];
  let queue = before;
  let version = 7;
  let reads = 0;
  const posts: Call[] = [];
  const reflows = () => posts.filter((post) => post.path === REFLOW);
  const fetchMock = vi.fn(async (path: string, init?: RequestInit) => {
    if (init?.method === "POST") {
      const call = { path, body: JSON.parse(String(init.body)) as Record<string, unknown> };
      posts.push(call);
      if (path === REFLOW && call.body.mode === "preview") {
        await planned?.();
        // Each preview has its own ID.
        return json({ ...preview, queue_version: version, preview_id: `pv-${reflows().length}` });
      }
      if (path === REFLOW) {
        const custom = await apply?.();
        if (custom) return custom;
        const to = new Map(preview.moves.map((m) => [m.item_id, m.to_printer_id]));
        queue = before.map((item) => ({ ...item, printer_id: to.get(item.id) ?? item.printer_id }));
        version += 1;
        return json({ mode: "apply", moves: preview.moves, version, undo_token: "undo-1" });
      }
      if (path === `${QUEUE}/undo`) {
        queue = before;
        version += 1;
        return json({ items: queue, version });
      }
      const reorder = /\/items\/([^/]+)\/position$/.exec(path);
      if (reorder) {
        version += 1;
        const item = queue.find(({ id }) => id === reorder[1])!;
        return json({ item, version, undo_token: "undo-2" });
      }
      return json({}, 405);
    }
    if (path === "/health")
      return json({
        ok: true,
        authenticated: true,
        authentication_required: true,
        capabilities: [],
        multi_user: false,
        registration_open: false,
        modules: [{ module: "farm", state: "on" }],
      });
    if (path === "/api/v2/printers") return json({ printers });
    if (path === "/api/v2/printer-checkoff") return json({ results: [] });
    if (path === QUEUE && reread && reflows().length > 1) return reread();
    if (path === QUEUE) {
      const answer = json({ items: queue, version });
      reads += 1;
      if (reads === 1) await firstRead;
      return answer;
    }
    if (path === "/api/v2/schedule") return schedule();
    return json({}, 404);
  });
  vi.stubGlobal("fetch", fetchMock);
  const router = createMemoryRouter(routes, { initialEntries: [path] });
  const queryClient = createQueryClient();
  queryClient.setDefaultOptions({
    ...queryClient.getDefaultOptions(),
    queries: { ...queryClient.getDefaultOptions().queries, retryDelay: 0 },
  });
  const app = <App router={router} queryClient={queryClient} />;
  render(strict ? <StrictMode>{app}</StrictMode> : app);
  return { posts, router, reflows };
}

const STRIP = "Target printers after Reflow";
const trigger = () => screen.findByRole("button", { name: "Reflow the queue…" });
const dialog = () => screen.findByRole("dialog", { name: "Reflow the queue" });
const openWithF = async () => {
  await trigger();
  fireEvent.keyDown(document.body, { key: "f" });
  const box = await dialog();
  await within(box).findByText(/^Moves 2 plates/);
  return box;
};
const applyButton = (box: HTMLElement) => within(box).getByRole("button", { name: "Apply reflow" });

afterEach(() => {
  vi.useRealTimers();
  cleanup();
  onlineManager.setOnline(true);
  vi.unstubAllGlobals();
  localStorage.clear();
});

describe("Reflow", () => {
  it.each(["/farm", "/today"])("F opens the preview on %s, on Keep the plan", async (path) => {
    const { reflows } = serve({ path });
    const box = await openWithF();
    expect(document.activeElement).toBe(within(box).getByRole("button", { name: "Keep the plan" }));
    expect(reflows().map((post) => post.body)).toEqual([{ mode: "preview" }]);
    fireEvent.click(document.activeElement!);
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(reflows()).toHaveLength(1);
  });

  it("sums the moves, gives each reason, and shows hostile names as text", async () => {
    serve();
    const box = await openWithF();
    await within(box).findByText("Moves 2 plates to 2 printers: 154 g, 3 h.");
    const moves = within(within(box).getByRole("region", { name: "Plates that move" }));
    const [first, second] = moves.getAllByRole("listitem");
    expect(first!.textContent).toBe(
      `${HOSTILE} (Voron 2.4, 1 h, 66 g) from Core One 1 to Core One 2a fits: same profile, filament loaded`,
    );
    expect(second!.textContent).toContain("from Core One 1 to Trident");
    expect(box.querySelector("img")).toBeNull();
    const stays = within(within(box).getByRole("region", { name: "Plates that stay" }));
    expect(stays.getAllByRole("listitem").map((li) => li.textContent)).toEqual([
      "c.gcode (Voron 2.4, 1 min, 5 g): Spool too lightNo printer can take this file: 1 spool_too_light",
      "d.gcode (Voron 2.4, 1 min, 5 g): Nozzle mismatchNo printer can take this file: 1 nozzle_mismatch",
    ]);
  });

  it("draws each target's plates on one time scale, new ones last and marked", async () => {
    const timeless = structuredClone(SCHEDULE);
    timeless.printers[1]!.blocks.push(block("old", null, 10));
    serve({ schedule: () => json(timeless) });
    const strip = within(await openWithF()).getByRole("region", { name: STRIP });
    const bars = within(strip)
      .getAllByRole("listitem")
      .map((li) => [
        li.textContent,
        li.dataset.new,
        Math.round(parseFloat(li.style.getPropertyValue("--pp-bar"))),
      ]);
    expect(bars).toEqual([
      ["Bed to clear · held.gcode30 min", undefined, 25],
      ["Queued · old.gcodeTime not recorded", undefined, 0],
      [`New · ${HOSTILE}1 h`, "true", 50],
      ["New · b.gcode2 h", "true", 100],
    ]);
    expect(within(strip).getAllByRole("term")).toHaveLength(2);
  });

  it("draws a plate once when the schedule already has it on its new printer", async () => {
    const later = structuredClone(SCHEDULE);
    const [from, to] = later.printers;
    to!.blocks.push(...from!.blocks.splice(0, 1));
    serve({ schedule: () => json(later) });
    const strip = within(await openWithF()).getByRole("region", { name: STRIP });
    expect(
      within(strip)
        .getAllByRole("listitem")
        .map((li) => li.textContent),
    ).toEqual(["Bed to clear · held.gcode30 min", `New · ${HOSTILE}1 h`, "New · b.gcode2 h"]);
  });

  it("applies once after one confirm, sends nothing, and is undone in one step", async () => {
    const { posts } = serve();
    const box = await openWithF();
    fireEvent.click(applyButton(box), { detail: 1 });
    fireEvent.click(applyButton(box), { detail: 2 });
    await screen.findByText("Last change: Reflow moved 2 plates");
    expect(screen.queryByRole("dialog")).toBeNull();
    await waitFor(() =>
      expect(screen.getByRole("row", { name: /b\.gcode/ }).textContent).toContain("Trident"),
    );
    expect(screen.getByText("Reflow moved 2 plates. Undo with Ctrl+Z.")).toBeTruthy();
    fireEvent.keyDown(document.body, { key: "z", ctrlKey: true });
    await screen.findByText("Undone: Reflow moved 2 plates");
    expect(screen.queryByText(/Undo with Ctrl\+Z/)).toBeNull();
    await waitFor(() =>
      expect(screen.getByRole("row", { name: /b\.gcode/ }).textContent).toContain("Core One 1"),
    );
    expect(posts).toEqual([
      { path: REFLOW, body: { mode: "preview" } },
      { path: REFLOW, body: { mode: "apply", preview_id: "pv-1" } },
      { path: `${QUEUE}/undo`, body: { undo_token: "undo-1" } },
    ]);
  });

  it.each([
    [
      "queue_changed",
      () => problem(409, "queue_changed"),
      /changed since this preview, so nothing moved/,
    ],
    [
      "not_found",
      () => problem(404, "not_found"),
      /may have been applied already, so check the queue/,
    ],
    [
      "a 404 cut off on its way",
      () => new Response('{"type":', { status: 404 }),
      /may have been applied already, so check the queue/,
    ],
    ["a lost answer", () => Promise.reject(new TypeError("network")), /may have moved/],
    ["a 503 that is not the core's", () => json({}, 503), /may have moved/],
    ["a busy core", busyCore, /too busy to answer, so check the queue/],
  ])("on %s it says so, leaves no undo step and previews again", async (_, apply, words) => {
    const { reflows } = serve({ apply });
    const box = await openWithF();
    fireEvent.click(applyButton(box), { detail: 1 });
    expect((await within(box).findByRole("alert")).textContent).toMatch(words);
    expect(screen.queryByText(/^Last change:/)).toBeNull();
    expect(applyButton(box).getAttribute("aria-disabled")).toBe("true");
    fireEvent.click(within(box).getByRole("button", { name: "Preview again" }));
    await waitFor(() => expect(applyButton(box).getAttribute("aria-disabled")).toBeNull());
    expect(within(box).queryByRole("alert")).toBeNull();
    expect(reflows().map((post) => post.body.mode)).toEqual(["preview", "apply", "preview"]);
  });

  it("shows the outcome of a lost Apply while the queue read hangs", async () => {
    serve({
      apply: () => Promise.reject(new TypeError("network")),
      reread: () => new Promise(() => {}),
    });
    const box = await openWithF();
    fireEvent.click(applyButton(box), { detail: 1 });
    expect((await within(box).findByRole("alert")).textContent).toMatch(/may have moved/);
    fireEvent.click(within(box).getByRole("button", { name: "Keep the plan" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  });

  it.each([
    ["/farm", "t", () => Promise.reject(new TypeError("network")), /^Reflow, .*may have moved/],
    ["/today", "f", () => problem(409, "queue_changed"), /^Reflow, .*so nothing moved/],
  ])("keeps the outcome of an Apply whose screen, %s, was left", async (path, key, end, words) => {
    let answer = () => {};
    serve({ path, apply: () => new Promise((done) => (answer = () => done(end()))) });
    const box = await openWithF();
    fireEvent.click(applyButton(box), { detail: 1 });
    await within(box).findByRole("button", { name: "Applying…" });
    fireEvent.keyDown(document.body, { key: "g" });
    fireEvent.keyDown(document.body, { key });
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    await trigger();
    await act(async () => answer());
    expect((await screen.findByText(words)).getAttribute("role")).toBe("alert");
    expect(screen.queryByText(/^Last change:/)).toBeNull();
  });

  it("tells the outcome until it is dismissed or a Reflow is applied again", async () => {
    let answer = (_: Response | Promise<Response>) => {};
    const { router } = serve({ apply: () => new Promise((done) => (answer = done)) });
    const refused = /^Reflow, .*so nothing moved/;
    const applyAndClose = async (end: () => Response | Promise<Response>) => {
      const box = await openWithF();
      fireEvent.click(applyButton(box), { detail: 1 });
      fireEvent.click(await within(box).findByRole("button", { name: "Close" }));
      await act(async () => answer(end()));
    };
    await applyAndClose(() => problem(409, "queue_changed"));
    await screen.findByText(refused);
    await act(() => router.navigate("/today"));
    expect(await screen.findByText(refused)).toBeTruthy();
    // The next one is lost with its dialog open. Its outcome replaces the older one.
    const box = await openWithF();
    fireEvent.click(applyButton(box), { detail: 1 });
    await waitFor(() => expect(screen.queryByText(refused)).toBeNull());
    await act(async () => answer(Promise.reject(new TypeError("network"))));
    await within(box).findByText(/may have moved/);
    fireEvent.click(within(box).getByRole("button", { name: "Keep the plan" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(screen.getByText(/^Reflow, /).textContent).toMatch(/may have moved/);
    await applyAndClose(() => problem(409, "queue_changed"));
    await screen.findByText(refused);
    fireEvent.click(screen.getByRole("button", { name: "Dismiss" }));
    await waitFor(() => expect(screen.queryByText(refused)).toBeNull());
    expect(document.activeElement).toBe(await trigger());
  });

  /** Applies one Reflow, then a second whose answer the test holds, and closes its dialog. */
  const secondReflow = async (more: Parameters<typeof serve>[0] = {}) => {
    let answer = (_: Response | Promise<Response>) => {};
    let applies = 0;
    const served = serve({
      ...more,
      apply: () =>
        (applies += 1) === 1 ? undefined : new Promise<Response>((done) => (answer = done)),
    });
    fireEvent.click(applyButton(await openWithF()), { detail: 1 });
    await screen.findByText("Last change: Reflow moved 2 plates");
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    const box = await openWithF();
    fireEvent.click(applyButton(box), { detail: 1 });
    fireEvent.click(await within(box).findByRole("button", { name: "Close" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    const undo = () => fireEvent.keyDown(document.body, { key: "z", ctrlKey: true });
    const undos = () => served.posts.filter((post) => post.path === `${QUEUE}/undo`);
    return {
      answer: (end: Response | Promise<Response>) => act(async () => answer(end)),
      undo,
      undos,
    };
  };

  it("never undoes the Reflow before one that is unanswered or lost", async () => {
    const { answer, undo, undos } = await secondReflow();
    undo();
    fireEvent.click(screen.getByRole("button", { name: "Undo" }), { detail: 0 });
    await answer(Promise.reject(new TypeError("network")));
    await screen.findByText(/^Reflow, .*may have moved/);
    expect(screen.queryByText(/^Last change:/)).toBeNull();
    undo();
    await act(() => new Promise((settled) => setTimeout(settled, 20)));
    expect(undos()).toEqual([]);
  });

  it("never undoes the Reflow before one whose answer is lost at that moment", async () => {
    const { answer, undo, undos } = await secondReflow();
    await act(async () => {
      const lost = answer(problem(503, "unavailable"));
      // The answer is in, and the page still offers the Undo.
      for (let turn = 0; turn < 200 && screen.queryByText(/^Reflow, /) === null; turn += 1) {
        await Promise.resolve();
        undo();
      }
      expect(screen.getByText(/^Last change:/)).toBeTruthy();
      await lost;
    });
    await screen.findByText(/^Reflow, .*may have moved/);
    expect(undos()).toEqual([]);
  });

  it("keeps the Undo of a reorder that followed a lost Reflow", async () => {
    let lose = () => {};
    const { posts } = serve({
      apply: () => new Promise((_, reject) => (lose = () => reject(new TypeError("network")))),
    });
    const box = await openWithF();
    fireEvent.click(applyButton(box), { detail: 1 });
    fireEvent.click(await within(box).findByRole("button", { name: "Close" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    const row = screen.getByRole("row", { name: /b\.gcode/ });
    fireEvent.keyDown(row, { key: "ArrowUp", altKey: true });
    const last = await screen.findByText(/^Last change:/);
    await act(async () => lose());
    await screen.findByText(/^Reflow, .*may have moved/);
    expect(last.isConnected).toBe(true);
    fireEvent.keyDown(document.body, { key: "z", ctrlKey: true });
    await waitFor(() =>
      expect(posts.at(-1)).toEqual({ path: `${QUEUE}/undo`, body: { undo_token: "undo-2" } }),
    );
  });

  it("returns focus to the Reflow button when F was pressed on an Undo that is gone", async () => {
    let lost = false;
    serve({ apply: () => (lost ? problem(503, "unavailable") : undefined) });
    fireEvent.click(applyButton(await openWithF()), { detail: 1 });
    await screen.findByText("Last change: Reflow moved 2 plates");
    lost = true;
    screen.getByRole("button", { name: "Undo" }).focus();
    fireEvent.keyDown(document.activeElement!, { key: "f" });
    const box = await dialog();
    await within(box).findByText(/^Moves 2 plates/);
    fireEvent.click(applyButton(box), { detail: 1 });
    await within(box).findByRole("alert");
    fireEvent.click(within(box).getByRole("button", { name: "Keep the plan" }));
    const button = await trigger();
    await waitFor(() => expect(document.activeElement).toBe(button));
  });

  it.each([
    ["refused", () => problem(409, "queue_changed"), /^Reflow, .*so nothing moved/],
    ["was too busy to take", busyCore, /^Reflow, .*too busy to answer, so check the queue/],
    ["no longer has", () => problem(404, "not_found"), /^Reflow, .*may have been applied already/],
  ])("still undoes the Reflow before one that the core %s", async (_, end, words) => {
    const { answer, undo, undos } = await secondReflow();
    await answer(end());
    await screen.findByText(words);
    // Once the queue has been read at the version that Reflow left.
    await screen.findByText("Last change: Reflow moved 2 plates");
    undo();
    await waitFor(() => expect(undos()).toHaveLength(1));
  });

  it.each([
    ["was too busy", busyCore],
    ["no longer had the preview", () => problem(404, "not_found")],
  ])("offers no Undo after a second try for which the core %s", async (_, end) => {
    let landed = false;
    const { answer, undo, undos } = await secondReflow({
      reread: () => json({ items: [plate("b", "p3")], version: landed ? 9 : 8 }),
    });
    expect(screen.getByText(/^Last change:/)).toBeTruthy();
    // The first try moved the plates and lost its answer; the browser's own second one is refused.
    landed = true;
    await answer(end());
    await screen.findByText(/^Reflow, .*check the queue/);
    expect(screen.queryByText(/^Last change:/)).toBeNull();
    undo();
    await act(() => new Promise((settled) => setTimeout(settled, 20)));
    expect(screen.queryByText(/^Last change:/)).toBeNull();
    expect(undos()).toEqual([]);
  });

  it("offers no Undo of a change that a later queue read on another screen shows is not the last", async () => {
    let reachable = false;
    let applied = false;
    const { posts, router } = serve({
      apply: () => ((applied = true), busyCore()),
      reread: () =>
        reachable ? json({ items: [plate("b", "p3")], version: 9 }) : problem(503, "unavailable"),
    });
    const row = await screen.findByRole("row", { name: /b\.gcode/ });
    fireEvent.keyDown(row, { key: "ArrowUp", altKey: true });
    await screen.findByText(/^Last change:/);
    await act(() => router.navigate("/today"));
    // Today reads no queue while no print has failed.
    const box = await openWithF();
    fireEvent.click(applyButton(box), { detail: 1 });
    await within(box).findByRole("alert");
    expect(applied).toBe(true);
    fireEvent.click(within(box).getByRole("button", { name: "Keep the plan" }));
    const undo = () => fireEvent.keyDown(document.body, { key: "z", ctrlKey: true });
    await waitFor(() => expect(screen.queryByText(/^Last change:/)).toBeNull());
    undo();
    reachable = true;
    await act(() => router.navigate("/farm"));
    await screen.findByRole("row", { name: /b\.gcode/ });
    await act(() => new Promise((settled) => setTimeout(settled, 20)));
    expect(screen.queryByText(/^Last change:/)).toBeNull();
    undo();
    await act(() => new Promise((settled) => setTimeout(settled, 20)));
    expect(posts.filter((post) => post.path === `${QUEUE}/undo`)).toEqual([]);
  });

  it("offers the Undo again on Today, which reads the queue for it", async () => {
    const { router } = serve({ apply: busyCore });
    const row = await screen.findByRole("row", { name: /b\.gcode/ });
    fireEvent.keyDown(row, { key: "ArrowUp", altKey: true });
    await screen.findByText(/^Last change:/);
    await act(() => router.navigate("/today"));
    const box = await openWithF();
    fireEvent.click(applyButton(box), { detail: 1 });
    await within(box).findByRole("alert");
    fireEvent.click(within(box).getByRole("button", { name: "Keep the plan" }));
    expect(await screen.findByText(/^Last change:/)).toBeTruthy();
  });

  it("offers the Undo again on Today after the user left it while it read the queue", async () => {
    let hangs = true;
    const { router } = serve({
      apply: busyCore,
      reread: () =>
        hangs ? new Promise<Response>(() => {}) : json({ items: [plate("b", "p1")], version: 8 }),
    });
    const row = await screen.findByRole("row", { name: /b\.gcode/ });
    fireEvent.keyDown(row, { key: "ArrowUp", altKey: true });
    await screen.findByText(/^Last change:/);
    await act(() => router.navigate("/today"));
    const box = await openWithF();
    fireEvent.click(applyButton(box), { detail: 1 });
    await within(box).findByRole("alert");
    fireEvent.click(within(box).getByRole("button", { name: "Keep the plan" }));
    await act(() => router.navigate("/schedule"));
    hangs = false;
    await act(() => router.navigate("/today"));
    expect(await screen.findByText(/^Last change:/)).toBeTruthy();
  });

  it("offers the Undo again on Today once a core that was down for longer can be read", async () => {
    let reads = 0;
    let down = true;
    serve({
      apply: busyCore,
      reread: () => {
        reads += 1;
        return down ? busyCore() : json({ items: [plate("b", "p1")], version: 8 });
      },
    });
    const row = await screen.findByRole("row", { name: /b\.gcode/ });
    fireEvent.keyDown(row, { key: "ArrowUp", altKey: true });
    await screen.findByText(/^Last change:/);
    fireEvent.click(document.querySelector('a[href="/today"]')!);
    const box = await openWithF();
    vi.useFakeTimers({ shouldAdvanceTime: true });
    fireEvent.click(applyButton(box), { detail: 1 });
    await within(box).findByRole("alert");
    fireEvent.click(within(box).getByRole("button", { name: "Keep the plan" }));
    // The read and its three retries all fail.
    await waitFor(() => expect(reads).toBeGreaterThanOrEqual(4));
    expect(screen.queryByText(/^Last change:/)).toBeNull();
    down = false;
    await act(() => vi.advanceTimersByTimeAsync(DOUBT_POLL_MS));
    expect(await screen.findByText(/^Last change:/)).toBeTruthy();
    // It is known now, so the queue is left alone.
    const told = reads;
    await act(() => vi.advanceTimersByTimeAsync(3 * DOUBT_POLL_MS));
    expect(reads).toBe(told);
  });

  it.each([
    ["was too busy", busyCore],
    ["no longer had the preview", () => problem(404, "not_found")],
  ])("reads no queue on Today when the core %s and there is no Undo", async (_, end) => {
    let reads = 0;
    serve({
      path: "/today",
      apply: end,
      reread: () => ((reads += 1), json({ items: [plate("b", "p1")], version: 7 })),
    });
    const box = await openWithF();
    fireEvent.click(applyButton(box), { detail: 1 });
    await within(box).findByRole("alert");
    await act(() => new Promise((settled) => setTimeout(settled, 30)));
    expect(reads).toBe(0);
  });

  it("applies a plan once when Enter and a click arrive together", async () => {
    const { reflows } = serve({});
    const button = applyButton(await openWithF());
    act(() => {
      button.click();
      button.click();
    });
    await screen.findByText("Last change: Reflow moved 2 plates");
    expect(reflows().map((post) => post.body.mode)).toEqual(["preview", "apply"]);
  });

  it("keeps the outcome when the dialog closes just as the answer is lost", async () => {
    let lose = () => {};
    const { reflows } = serve({
      apply: () => new Promise((_, reject) => (lose = () => reject(new TypeError("network")))),
    });
    const box = await openWithF();
    fireEvent.click(applyButton(box), { detail: 1 });
    const close = await within(box).findByRole("button", { name: "Close" });
    await act(async () => {
      lose();
      // The answer is in, and the dialog has not shown it yet.
      for (let turn = 0; turn < 20; turn += 1) await Promise.resolve();
      expect(within(box).queryByRole("alert")).toBeNull();
      fireEvent.click(close, { detail: 1 });
    });
    expect((await screen.findByText(/^Reflow, .*may have moved/)).getAttribute("role")).toBe(
      "alert",
    );
    expect(reflows()).toHaveLength(2);
  });

  it("stops saying that a Reflow is being applied once it has its answer", async () => {
    let refuse = () => {};
    serve({
      apply: () => new Promise((done) => (refuse = () => done(problem(409, "queue_changed")))),
    });
    const box = await openWithF();
    fireEvent.click(applyButton(box), { detail: 1 });
    fireEvent.click(await within(box).findByRole("button", { name: "Close" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    fireEvent.keyDown(document.body, { key: "f" });
    // Beside the button, and in the live region.
    expect(await screen.findAllByText(/^A Reflow is still being applied/)).toHaveLength(2);
    await act(async () => refuse());
    await screen.findByText(/^Reflow, .*so nothing moved/);
    expect(screen.queryByText(/still being applied/)).toBeNull();
  });

  it("announces on Today that an Apply pressed on Farm moved the plates", async () => {
    let answer = () => {};
    const { router } = serve({
      apply: () => new Promise<undefined>((done) => (answer = () => done(undefined))),
    });
    const box = await openWithF();
    fireEvent.click(applyButton(box), { detail: 1 });
    fireEvent.click(await within(box).findByRole("button", { name: "Close" }));
    await act(() => router.navigate("/today"));
    await trigger();
    await act(async () => answer());
    const said = await screen.findByText("Reflow moved 2 plates. Undo with Ctrl+Z.");
    expect(said.closest('[role="status"]')).toBeTruthy();
  });

  it("returns focus to the Reflow button when the plan moves the focused row out of view", async () => {
    serve();
    const filters = within(await screen.findByRole("group", { name: "Queue filters" }));
    fireEvent.click(filters.getByRole("button", { name: /^Printer/ }));
    fireEvent.click(await screen.findByRole("menuitemradio", { name: /^Core One 1/ }));
    await waitFor(() => expect(screen.queryByRole("menu")).toBeNull());
    const row = screen.getByRole("row", { name: /b\.gcode/ });
    act(() => row.focus());
    fireEvent.keyDown(row, { key: "f" });
    const box = await dialog();
    await within(box).findByText(/^Moves 2 plates/);
    fireEvent.click(applyButton(box), { detail: 1 });
    await waitFor(() => expect(row.isConnected).toBe(false));
    const button = await trigger();
    await waitFor(() => expect(document.activeElement).toBe(button));
  });

  it("returns focus to a row that stays in view", async () => {
    serve();
    const row = await screen.findByRole("row", { name: /c\.gcode/ });
    act(() => row.focus());
    fireEvent.keyDown(row, { key: "f" });
    const box = await dialog();
    await within(box).findByText(/^Moves 2 plates/);
    fireEvent.click(applyButton(box), { detail: 1 });
    await screen.findByText("Last change: Reflow moved 2 plates");
    await act(() => new Promise((settled) => setTimeout(settled, 30)));
    expect(document.activeElement).toBe(row);
  });

  it("names a printer as it is now, also when the page still has its old name", async () => {
    const renamed = SCHEDULE.printers.map((p) =>
      p.printer_id === "p2" ? { ...p, printer_name: "Left bench" } : p,
    );
    serve({ schedule: () => json({ ...SCHEDULE, printers: renamed }) });
    const box = await openWithF();
    expect(box.textContent).toContain("from Core One 1 to Left bench");
    expect(box.textContent).not.toContain("Core One 2");
  });

  it.each(["Core One", "Core  One"])(
    "tells printers named Core One and %j apart",
    async (other) => {
      const alike = SCHEDULE.printers.map((p) =>
        p.printer_id === "p1"
          ? p
          : { ...p, printer_name: p.printer_id === "p2" ? "Core One" : other },
      );
      serve({ schedule: () => json({ ...SCHEDULE, printers: alike }) });
      const box = await openWithF();
      expect(box.textContent).toContain("from Core One 1 to Core One (printer p2)");
      expect(box.textContent).toContain(`from Core One 1 to ${other} (printer p3)`);
    },
  );

  it("shows no plan before its printer names are read, and IDs when they cannot be", async () => {
    let answer = (_: Response) => {};
    serve({ schedule: () => new Promise<Response>((done) => (answer = done)) });
    await trigger();
    fireEvent.keyDown(document.body, { key: "f" });
    const box = await dialog();
    await act(() => new Promise((settled) => setTimeout(settled, 30)));
    expect(within(box).getByText("Checking which queued plates can move…")).toBeTruthy();
    expect(applyButton(box).getAttribute("aria-disabled")).toBe("true");
    await act(async () => answer(problem(500, "internal")));
    await within(box).findByText(/^Moves 2 plates/);
    expect(box.textContent).toContain("from printer p1 to printer p2");
    expect(box.textContent).not.toContain("Core One");
  });

  it("returns focus to the Reflow button when the user chose another row meanwhile", async () => {
    let answer = () => {};
    let queue = (_: Response) => {};
    serve({
      apply: () => new Promise<undefined>((done) => (answer = () => done(undefined))),
      reread: () => new Promise<Response>((done) => (queue = done)),
    });
    const row = (name: RegExp) => screen.findByRole("row", { name });
    const first = await row(/b\.gcode/);
    act(() => first.focus());
    fireEvent.keyDown(first, { key: "f" });
    const box = await dialog();
    await within(box).findByText(/^Moves 2 plates/);
    fireEvent.click(applyButton(box), { detail: 1 });
    fireEvent.click(await within(box).findByRole("button", { name: "Close" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    const second = await row(/onerror/);
    act(() => second.focus());
    await act(async () => answer());
    await screen.findByText("Last change: Reflow moved 2 plates");
    // The row chosen since goes; the one that was focused first stays.
    await act(async () => queue(json({ items: [plate("b", "p3")], version: 8 })));
    await waitFor(() => expect(second.isConnected).toBe(false));
    const button = await trigger();
    await waitFor(() => expect(document.activeElement).toBe(button));
    const stays = await row(/b\.gcode/);
    act(() => stays.focus());
    expect(document.activeElement).toBe(stays);
  });

  it("still returns focus when the outcome was dismissed before the queue was read", async () => {
    let queue = (_: Response) => {};
    serve({
      apply: () => problem(503, "unavailable"),
      reread: () => new Promise<Response>((done) => (queue = done)),
    });
    const box = await openWithF();
    fireEvent.click(applyButton(box), { detail: 1 });
    await within(box).findByRole("alert");
    fireEvent.click(within(box).getByRole("button", { name: "Keep the plan" }));
    fireEvent.click(await screen.findByRole("button", { name: "Dismiss" }));
    await waitFor(() => expect(screen.queryByText(/^Reflow, /)).toBeNull());
    const gone = await screen.findByRole("row", { name: /onerror/ });
    act(() => gone.focus());
    await act(async () => queue(json({ items: [plate("b", "p3")], version: 8 })));
    await waitFor(() => expect(gone.isConnected).toBe(false));
    const button = await trigger();
    await waitFor(() => expect(document.activeElement).toBe(button));
    expect(screen.queryByText(/^Reflow, /)).toBeNull();
  });

  it("returns focus to the Reflow button when F was pressed on Dismiss", async () => {
    let refuse = true;
    serve({ apply: () => (refuse ? problem(409, "queue_changed") : undefined) });
    const box = await openWithF();
    fireEvent.click(applyButton(box), { detail: 1 });
    await within(box).findByRole("alert");
    fireEvent.click(within(box).getByRole("button", { name: "Keep the plan" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    refuse = false;
    screen.getByRole("button", { name: "Dismiss" }).focus();
    fireEvent.keyDown(document.activeElement!, { key: "f" });
    const again = await dialog();
    await within(again).findByText(/^Moves 2 plates/);
    fireEvent.click(applyButton(again), { detail: 1 });
    await screen.findByText("Last change: Reflow moved 2 plates");
    const button = await trigger();
    await waitFor(() => expect(document.activeElement).toBe(button));
  });

  it("starts no second Reflow, on either screen, before the first has its answer", async () => {
    let refuse = () => {};
    const { reflows } = serve({
      apply: () => new Promise((done) => (refuse = () => done(problem(409, "queue_changed")))),
    });
    fireEvent.click(applyButton(await openWithF()), { detail: 1 });
    await screen.findByRole("button", { name: "Applying…" });
    fireEvent.keyDown(document.body, { key: "g" });
    fireEvent.keyDown(document.body, { key: "t" });
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    fireEvent.click(await trigger(), { detail: 1 });
    fireEvent.keyDown(document.body, { key: "f" });
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(reflows()).toHaveLength(2);
    await act(async () => refuse());
    await screen.findByText(/^Reflow, .*so nothing moved/);
    await openWithF();
    expect(reflows()).toHaveLength(3);
  });

  it.each([
    ["Escape", (box: HTMLElement) => fireEvent.keyDown(box, { key: "Escape" })],
    [
      "Close",
      (box: HTMLElement) => fireEvent.click(within(box).getByRole("button", { name: "Close" })),
    ],
  ])(
    "closes with %s while an Apply gets no answer, and still tells its outcome",
    async (_, leave) => {
      let answer = () => {};
      const { reflows } = serve({
        apply: () => new Promise<undefined>((done) => (answer = () => done(undefined))),
      });
      const box = await openWithF();
      fireEvent.click(applyButton(box), { detail: 1 });
      await within(box).findByRole("button", { name: "Applying…" });
      leave(box);
      await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
      expect((await trigger()).getAttribute("aria-disabled")).toBe("true");
      screen.getByText(/^A Reflow is still being applied/);
      await act(async () => answer());
      await screen.findByText("Last change: Reflow moved 2 plates");
      expect(screen.queryByText(/still being applied/)).toBeNull();
      expect((await trigger()).getAttribute("aria-disabled")).toBeNull();
      expect(reflows()).toHaveLength(2);
    },
  );

  it("never holds an Apply pressed offline to send it on reconnect", async () => {
    const { reflows } = serve({ apply: () => Promise.reject(new TypeError("offline")) });
    const box = await openWithF();
    act(() => onlineManager.setOnline(false));
    fireEvent.click(applyButton(box), { detail: 1 });
    await within(box).findByRole("alert");
    const sent = reflows().length;
    await act(async () => {
      onlineManager.setOnline(true);
      await new Promise((settled) => setTimeout(settled, 20));
    });
    expect(reflows()).toHaveLength(sent);
  });

  it("keeps the refusal on Farm when the queue has emptied", async () => {
    serve({
      apply: () => problem(409, "queue_changed"),
      reread: () => json({ items: [], version: 9 }),
    });
    const box = await openWithF();
    fireEvent.click(applyButton(box), { detail: 1 });
    await screen.findByText("No sends in the queue.");
    expect((await within(box).findByRole("alert")).textContent).toMatch(/so nothing moved/);
    fireEvent.click(within(box).getByRole("button", { name: "Keep the plan" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(screen.getByRole("button", { name: "Reflow the queue…" })).toBeTruthy();
  });

  it("offers its Undo and the new queue when it is applied before the queue has loaded", async () => {
    let release = () => {};
    const { posts } = serve({ firstRead: new Promise((done) => (release = done)) });
    const box = await openWithF();
    fireEvent.click(applyButton(box), { detail: 1 });
    await screen.findByText("Last change: Reflow moved 2 plates");
    await act(async () => release());
    await waitFor(() =>
      expect(screen.getByRole("row", { name: /b\.gcode/ }).textContent).toContain("Trident"),
    );
    fireEvent.keyDown(document.body, { key: "z", ctrlKey: true });
    await screen.findByText("Undone: Reflow moved 2 plates");
    expect(posts.at(-1)).toEqual({ path: `${QUEUE}/undo`, body: { undo_token: "undo-1" } });
  });

  it("keeps an Enter held through a lost answer from previewing again or closing", async () => {
    const { reflows } = serve({ apply: () => Promise.reject(new TypeError("network")) });
    const box = await openWithF();
    fireEvent.click(applyButton(box));
    const alert = await within(box).findByRole("alert");
    const again = within(box).getByRole("button", { name: "Preview again" });
    // `fireEvent` returns false when the repeat was stopped before it could press the button.
    expect(fireEvent.keyDown(again, { key: "Enter", repeat: true })).toBe(false);
    const keep = within(box).getByRole("button", { name: "Keep the plan" });
    expect(fireEvent.keyDown(keep, { key: "Enter", repeat: true })).toBe(false);
    expect(reflows()).toHaveLength(2);
    // The outcome sits with the choices, which stay in view under a long plan.
    expect(alert.parentElement).toBe(again.closest(".pp-reflow-foot"));
  });

  it("never applies a new plan with a press aimed at what was there before it", async () => {
    vi.useFakeTimers({ toFake: ["performance"] });
    const held: Promise<void>[] = [];
    const { reflows } = serve({
      planned: () => held[0],
      apply: () => problem(409, "queue_changed"),
    });
    const press = (button: HTMLElement) => {
      const at = { clientX: 100, clientY: 800, button: 0 };
      fireEvent.pointerDown(button, at);
      fireEvent.pointerUp(button, at);
      fireEvent.click(button, { ...at, detail: 1 });
    };
    const box = await openWithF();
    await within(box).findByText(/^Moves .* g, /);
    fireEvent.click(applyButton(box));
    const again = await within(box).findByRole("button", { name: "Preview again" });
    let answer = () => {};
    held.push(new Promise((done) => (answer = done)));
    press(again);
    await within(box).findByText("Checking which queued plates can move…");
    // The core takes longer to answer than a double click lasts.
    vi.advanceTimersByTime(1100);
    await act(async () => answer());
    await within(box).findByText(/^Moves .* g, /);
    vi.advanceTimersByTime(200);
    press(applyButton(box));
    vi.advanceTimersByTime(900);
    press(applyButton(box));
    await within(box).findByRole("alert");
    const modes = reflows().map((post) => post.body.mode);
    expect(modes).toEqual(["preview", "apply", "preview", "apply"]);
    fireEvent.blur(window);
    vi.useRealTimers();
  });

  it("says why Apply is off while it checks, and names nothing that is not there", async () => {
    let answer = () => {};
    serve({
      apply: () => new Promise((done) => (answer = () => done(problem(409, "queue_changed")))),
    });
    await trigger();
    fireEvent.keyDown(document.body, { key: "f" });
    const box = screen.getByRole("dialog", { name: "Reflow the queue" });
    const why = () => {
      const id = applyButton(box).getAttribute("aria-describedby");
      return id && document.getElementById(id)!.textContent;
    };
    expect(why()).toBe("Checking which queued plates can move…");
    await waitFor(() => expect(applyButton(box).getAttribute("aria-disabled")).toBeNull());
    expect(why()).toBeNull();
    fireEvent.click(applyButton(box));
    const pending = await within(box).findByRole("button", { name: "Applying…" });
    expect(pending.getAttribute("aria-disabled")).toBe("true");
    expect(pending.getAttribute("aria-describedby")).toBeNull();
    await act(async () => answer());
    await within(box).findByRole("alert");
    expect(why()).toMatch(/so nothing moved/);
  });

  it("previews once under StrictMode", async () => {
    const { reflows } = serve({ strict: true });
    await openWithF();
    expect(reflows()).toHaveLength(1);
  });

  it("offers nothing to apply when no plate moves", async () => {
    const { reflows } = serve({ preview: { ...PREVIEW, moves: [] } });
    await trigger();
    fireEvent.keyDown(document.body, { key: "f" });
    const box = await dialog();
    await within(box).findByText("No plate can move now.");
    expect(applyButton(box).getAttribute("aria-disabled")).toBe("true");
    fireEvent.click(applyButton(box), { detail: 1 });
    expect(reflows()).toHaveLength(1);
  });

  it("says that names and times could not be read when every plate stays", async () => {
    serve({ preview: { ...PREVIEW, moves: [] }, schedule: () => problem(500, "internal") });
    await trigger();
    fireEvent.keyDown(document.body, { key: "f" });
    await within(await dialog()).findByText(/^Could not read printer names and print times:/);
  });

  it("still lists the moves when print times cannot be read", async () => {
    serve({ schedule: () => problem(500, "internal") });
    const box = await openWithF();
    await within(box).findByText(/^Could not read printer names and print times:/);
    expect(within(box).getByText("Moves 2 plates to 2 printers.")).toBeTruthy();
    expect(applyButton(box).getAttribute("aria-disabled")).toBeNull();
  });

  it("leaves out an older schedule when it cannot be read again", async () => {
    let failing = false;
    const { router } = serve({
      path: "/schedule",
      schedule: () => (failing ? problem(500, "internal") : json(SCHEDULE)),
    });
    await screen.findByRole("heading", { name: "Schedule" });
    await screen.findAllByText(/held\.gcode/);
    failing = true;
    await act(() => router.navigate("/farm"));
    const box = await openWithF();
    await within(box).findByText(/^Could not read printer names and print times:/);
    expect(within(box).getByText("Moves 2 plates to 2 printers.")).toBeTruthy();
  });

  it("leaves F alone in a dialog, after G, held down, and when single keys are off", async () => {
    const { reflows, router } = serve();
    await trigger();
    fireEvent.keyDown(document.body, { key: "f", repeat: true });
    fireEvent.keyDown(document.body, { key: "f", ctrlKey: true });
    fireEvent.keyDown(document.body, { key: "g" });
    fireEvent.keyDown(document.body, { key: "f" });
    expect(router.state.location.pathname).toBe("/farm");
    expect(screen.queryByRole("dialog")).toBeNull();
    fireEvent.click(await screen.findByRole("button", { name: "b.gcode" }));
    await screen.findByRole("dialog", { name: "b.gcode" });
    fireEvent.keyDown(document.body, { key: "f" });
    expect(reflows()).toHaveLength(0);
    cleanup();
    localStorage.setItem("pp.characterShortcuts", "off");
    const off = serve();
    await trigger();
    fireEvent.keyDown(document.body, { key: "f" });
    expect(off.reflows()).toHaveLength(0);
    expect((await trigger()).getAttribute("aria-keyshortcuts")).toBeNull();
  });

  it("has no axe violations", async () => {
    serve();
    const box = await openWithF();
    await within(box).findByText(/^Moves .* g, /);
    const { violations } = await axe.run(box);
    expect(violations).toEqual([]);
  });
});
