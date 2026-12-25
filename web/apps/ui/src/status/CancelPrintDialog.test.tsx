import { afterEach, describe, expect, it, vi } from "vitest";
import type {
  CheckoffResultList,
  FarmPrinterList,
  Health,
  PrinterCancelReceipt,
} from "@print-partner/rust-client";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import axe from "axe-core";
import { createMemoryRouter } from "react-router";
import { App, createQueryClient } from "../App";
import { ConnectionOverride, OFFLINE_REASON, type ConnectionStatus } from "../frame/connection";
import { routes } from "../routes";
import { QueueUndoBar } from "../screen/queueUndo";
import {
  CancelPrintButton,
  cancelRefusal,
  useCancelPrint,
  printedText,
  watchingJob,
  type CancelTarget,
} from "./CancelPrintDialog";

type Job = CheckoffResultList["results"][number];
type Printer = FarmPrinterList["printers"][number];

const answer = (body: unknown, status = 200, type = "application/json") =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": type } });
const json = (body: unknown, status = 200) => answer(body, status);
const problem = (status: number, code: string, detail = `Refused: ${code}`) =>
  answer(
    { type: "urn:print-partner:problem:conflict", title: "Conflict", status, code, detail },
    status,
    "application/problem+json",
  );
const HEALTH: Health = {
  modules: [{ module: "farm", state: "on" }],
  ok: true,
  single_user_auth: true,
  single_user_setup_required: false,
  authenticated: true,
  authentication_required: true,
  registration_open: false,
  owner_mapping_required: false,
  multi_user: false,
  capabilities: [],
  degraded_detail: null,
  github_oauth_configured: false,
  discord_oauth_configured: false,
};
const PRINTING: Printer["state"] = {
  execution: "printing",
  bed_clear: "needs_clearing",
  display: "printing",
};
const printer = (id: string, name: string, state: Printer["state"]) =>
  ({
    id,
    name,
    model: "Synthetic",
    integration: { id: `${id}-host`, kind: "moonraker", connection: "c0de" },
    state,
    reason: null,
    last_heard_at: null,
    progress_percent: null,
    loaded_filaments: [],
  }) as Printer;

const AXE = {
  runOnly: {
    type: "tag" as const,
    values: ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22a", "wcag22aa"],
  },
  rules: { "color-contrast": { enabled: false } },
};

const FILE = "synthetic-plate.gcode";
const UNITS = [
  { part_id: 11, unit_index: 0, part_filename: "bracket.stl" },
  { part_id: 11, unit_index: 1, part_filename: "bracket.stl" },
  { part_id: 12, unit_index: 0, part_filename: null },
];

const target = (extra: Partial<CancelTarget> = {}): CancelTarget => ({
  printerId: "p1",
  printerName: "Micron",
  kind: "moonraker",
  execution: "printing",
  progress: 42,
  job: { filename: FILE, units: UNITS },
  ...extra,
});

const receipt = (extra: Partial<PrinterCancelReceipt> = {}): PrinterCancelReceipt => ({
  job_id: "job-1",
  filename: FILE,
  outcome: "cancelled",
  printed_seconds: 3_900,
  affected_units: [UNITS[0]!],
  detail: null,
  undoable: false,
  ...extra,
});

/** A fake core that answers the cancel with `answer` and records every request. */
function core(answer: () => Promise<Response> | Response) {
  const fetchMock = vi.fn(async (path: string, init?: RequestInit) => {
    if (init?.method === "POST" && path === "/api/v2/printers/p1/cancel") return answer();
    if (path === "/health") return json(HEALTH);
    return json({ title: "Not Found", status: 404 }, 404);
  });
  vi.stubGlobal("fetch", fetchMock);
  const posts = () =>
    fetchMock.mock.calls
      .filter(([, init]) => init?.method === "POST")
      .map(([path, init]) => ({ path, body: JSON.parse(String(init?.body)) }));
  return { fetchMock, posts };
}

/** A screen as the real ones hold it: the dialog lives beside the trigger, not in it. */
function Screen({ t, status }: { t: CancelTarget | null; status: ConnectionStatus }) {
  const cancel = useCancelPrint();
  return (
    <ConnectionOverride status={status}>
      <main>
        <h1>Farm</h1>
        {t && <CancelPrintButton target={t} onOpen={cancel.open} />}
        <QueueUndoBar />
      </main>
      {cancel.dialog}
    </ConnectionOverride>
  );
}

let rerenderScreen: (t: CancelTarget | null) => void = () => {};

function renderButton(t: CancelTarget = target(), status: ConnectionStatus = "online") {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const tree = (next: CancelTarget | null) => (
    <QueryClientProvider client={client}>
      <Screen t={next} status={status} />
    </QueryClientProvider>
  );
  const view = render(tree(t));
  rerenderScreen = (next) => view.rerender(tree(next));
  return screen.getByRole("button", { name: "Cancel print on Micron" });
}

const dialog = () => screen.getByRole("alertdialog");
const holdButton = () => within(dialog()).getByRole("button", { name: "Cancel print" });
const open = () => {
  const trigger = renderButton();
  trigger.focus();
  fireEvent.click(trigger);
  return trigger;
};
/** Enter or Space on the hold button: a click with no pointer confirms at once. */
const confirmByKey = () => fireEvent.click(holdButton(), { detail: 0 });

afterEach(() => {
  cleanup();
  // The next test's first press is not the second click of this one's.
  fireEvent.blur(window);
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("GRE-2228 Cancel print trigger", () => {
  it.each<[string, Partial<CancelTarget>, ConnectionStatus, string]>([
    ["the core is offline", {}, "offline", OFFLINE_REASON],
    ["the printer has no host", { kind: null }, "online", "no host link"],
    ["the printer is Bambu", { kind: "bambu" }, "online", "status-only"],
    ["the printer is unreachable", { execution: "unreachable" }, "online", "cannot reach"],
    [
      "the printer state is unknown",
      { execution: "unknown" },
      "online",
      "does not know this printer's state",
    ],
    ["nothing is printing", { execution: "idle" }, "online", "Nothing is printing or paused"],
    ["no file is watched", { job: null }, "online", "does not know which file"],
  ])("is aria-disabled with a visible reason when %s", (_, extra, status, words) => {
    const fetchMock = core(() => json(receipt())).fetchMock;
    const trigger = renderButton(target(extra), status);
    expect(trigger.getAttribute("aria-disabled")).toBe("true");
    const reason = document.getElementById(trigger.getAttribute("aria-describedby") ?? "");
    expect(reason?.textContent).toContain(words);
    expect(reason?.closest("[aria-hidden='true']")).toBeNull();
    fireEvent.click(trigger);
    expect(screen.queryByRole("alertdialog")).toBeNull();
    expect(fetchMock.mock.calls.some(([, init]) => init?.method === "POST")).toBe(false);
  });

  it("is offered on a printing or paused Moonraker or PrusaLink printer", () => {
    expect(cancelRefusal(target(), false)).toBeNull();
    expect(cancelRefusal(target({ execution: "paused", kind: "prusalink" }), false)).toBeNull();
  });

  it("keeps the Bambu wording for Bambu, and words any other host generically", () => {
    expect(cancelRefusal(target({ kind: "bambu" }), false)).toContain("Bambu");
    const future = target({ kind: "octoprint" as unknown as CancelTarget["kind"] });
    expect(cancelRefusal(future, false)).toBe(
      "Print Partner cannot cancel on this type of printer. Cancel the print on the printer.",
    );
  });

  it("names the newest watched file on the printer", () => {
    const result = (
      id: string,
      printerId: string,
      created: string,
      state: Job["state"] = "watching",
    ) =>
      ({
        id,
        printer_id: printerId,
        filename: `${id}.gcode`,
        state,
        created_at: created,
        units: [],
      }) as unknown as Job;
    const results = [
      result("old", "p1", "2026-12-01T10:00:00Z"),
      result("new", "p1", "2026-12-01T12:00:00Z"),
      result("done", "p1", "2026-12-01T13:00:00Z", "awaiting_verify"),
      result("other", "p2", "2026-12-01T14:00:00Z"),
    ];
    expect(watchingJob(results, "p1")?.filename).toBe("new.gcode");
    expect(watchingJob(results, "p3")).toBeNull();
    expect(watchingJob(undefined, "p1")).toBeNull();
  });

  it("words printed time honestly", () => {
    expect(printedText(null)).toBe("Not recorded");
    expect(printedText(30)).toBe("Under a minute");
    expect(printedText(42 * 60)).toBe("42 min");
    expect(printedText(3_900)).toBe("1 h 5 min");
  });
});

describe("GRE-2228 Cancel print alertdialog", () => {
  it("summarises the risk, focuses Keep printing, and offers no default yes", async () => {
    core(() => json(receipt()));
    open();
    const box = dialog();
    expect(box.getAttribute("aria-modal")).toBe("true");
    expect(box.getAttribute("aria-labelledby")).toBeTruthy();
    expect(
      document.getElementById(box.getAttribute("aria-describedby") ?? "")?.textContent,
    ).toContain("This can't be undone");
    expect(box.textContent).toContain(FILE);
    expect(box.textContent).toContain("Not recorded");
    expect(box.textContent).toContain("42% done");
    expect(
      within(box)
        .getAllByRole("listitem")
        .map((li) => li.textContent),
    ).toEqual(["bracket.stl: 2 units", "Part 12: 1 unit"]);
    const keep = within(box).getByRole("button", { name: "Keep printing" });
    await waitFor(() => expect(document.activeElement).toBe(keep));
    // Two buttons only: the safe escape and the held destructive action. No Close.
    expect(
      within(box)
        .getAllByRole("button")
        .map((b) => b.textContent),
    ).toEqual(["Keep printing", "Cancel print"]);
    expect(holdButton().getAttribute("aria-describedby")).toBeTruthy();
  });

  it("has no axe violations open, or with the trigger disabled", async () => {
    core(() => json(receipt()));
    open();
    expect((await axe.run(document.body, AXE)).violations).toEqual([]);
    cleanup();
    renderButton(target({ kind: "bambu" }));
    expect((await axe.run(document.body, AXE)).violations).toEqual([]);
  });

  it("closes on Keep printing or Escape, sends nothing, and returns focus", async () => {
    const { posts } = core(() => json(receipt()));
    const trigger = open();
    fireEvent.click(within(dialog()).getByRole("button", { name: "Keep printing" }));
    expect(screen.queryByRole("alertdialog")).toBeNull();
    await waitFor(() => expect(document.activeElement).toBe(trigger));
    fireEvent.click(trigger);
    fireEvent.keyDown(dialog(), { key: "Escape" });
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
    await waitFor(() => expect(document.activeElement).toBe(trigger));
    expect(posts()).toEqual([]);
  });

  it("never sends with the press or the key that opened it", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const { posts } = core(() => json(receipt()));
    const trigger = renderButton();
    trigger.focus();
    const at = { button: 0, clientX: 295, clientY: 318 };
    const press = (button: HTMLElement, hold: number) => {
      fireEvent.pointerDown(button, at);
      act(() => vi.advanceTimersByTime(hold));
      fireEvent.pointerUp(button, at);
      fireEvent.click(button, { ...at, detail: 1 });
    };
    press(trigger, 30);
    act(() => vi.advanceTimersByTime(110));
    press(holdButton(), 875);
    expect(posts()).toEqual([]);
    fireEvent.click(within(dialog()).getByRole("button", { name: "Keep printing" }));
    await waitFor(() => expect(document.activeElement).toBe(trigger));

    fireEvent.keyDown(trigger, { key: "Enter" });
    fireEvent.click(trigger);
    const keep = within(dialog()).getByRole("button", { name: "Keep printing" });
    // `fireEvent` returns false when the repeat was stopped before it could press the button.
    expect(fireEvent.keyDown(keep, { key: "Enter", repeat: true })).toBe(false);
    fireEvent.keyUp(keep, { key: "Enter" });
  });

  it("sends only after a full hold, once, with the expected file and a request id", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const { posts } = core(() => json(receipt()));
    open();
    const button = holdButton();
    fireEvent.pointerDown(button, { button: 0, pointerId: 1 });
    act(() => vi.advanceTimersByTime(400));
    fireEvent.pointerUp(button, { pointerId: 1 });
    fireEvent.click(button, { detail: 1 });
    expect(posts()).toEqual([]);

    fireEvent.pointerDown(button, { button: 0, pointerId: 1 });
    act(() => vi.advanceTimersByTime(800));
    await screen.findByText(/Cancelled\. There is no Undo/);
    expect(posts()).toHaveLength(1);
    const [{ path, body }] = posts() as [{ path: string; body: Record<string, string> }];
    expect(path).toBe("/api/v2/printers/p1/cancel");
    expect(body.expected_filename).toBe(FILE);
    expect(body.request_id).toMatch(/^[\x21-\x7e]{1,64}$/);
  });

  it("reports a cancel with printed time and affected units, leaves the bed alone, and has no undo", async () => {
    const { posts } = core(() => json(receipt()));
    open();
    confirmByKey();
    const status = await screen.findByText(/Cancelled\. There is no Undo/);
    expect(status.textContent).toContain("bed state is unchanged");
    const box = dialog();
    expect(box.textContent).toContain("Micron cancelled synthetic-plate.gcode.");
    expect(box.textContent).toContain("1 h 5 min");
    expect(
      within(box)
        .getAllByRole("listitem")
        .map((li) => li.textContent),
    ).toEqual(["bracket.stl: 1 unit"]);
    expect(within(box).queryByRole("button", { name: "Cancel print" })).toBeNull();
    expect(within(box).queryByRole("button", { name: /undo/i })).toBeNull();
    // Ctrl+Z brings nothing back: no request, and the cancel still stands.
    fireEvent.keyDown(document.activeElement ?? document.body, { key: "z", ctrlKey: true });
    fireEvent.keyDown(document.body, { key: "z", metaKey: true });
    expect(posts()).toHaveLength(1);
    fireEvent.click(within(box).getByRole("button", { name: "Close" }));
    expect(screen.queryByRole("alertdialog")).toBeNull();
    expect(screen.queryByText(/Last change/)).toBeNull();
    fireEvent.keyDown(document.body, { key: "z", ctrlKey: true });
    expect(posts()).toHaveLength(1);
  });

  it.each<[string, () => Response | Promise<Response>]>([
    [
      "the printer did not answer",
      () =>
        json(
          receipt({
            outcome: "unknown",
            detail:
              "The cancel may have reached the printer and is never resent. Check the printer.",
          }),
        ),
    ],
    ["an earlier cancel is unresolved", () => problem(409, "cancel_outcome_unknown")],
    ["the job needs reconciling", () => problem(409, "reconciliation_required")],
    ["the answer was lost", () => Promise.reject(new TypeError("Failed to fetch"))],
    // It can be the answer to a second try that the browser made by itself.
    ["the session had ended", () => problem(401, "unauthenticated")],
  ])("explains an unknown outcome when %s and never sends again", async (_, answer) => {
    const { posts } = core(answer);
    open();
    fireEvent.keyDown(holdButton(), { key: "Enter" });
    confirmByKey();
    const alert = await within(dialog()).findByRole("alert");
    expect(alert.textContent).toContain("could not confirm whether Micron cancelled");
    expect(alert.textContent).toContain("will not send the cancel again");
    // The core's own reassurance is not repeated inside the banner.
    expect(alert.textContent).not.toContain("is never resent");
    expect(within(dialog()).queryByRole("button", { name: "Cancel print" })).toBeNull();
    const close = within(dialog()).getByRole("button", { name: "Close" });
    expect(document.activeElement).toBe(close);
    // Enter, still held, does not close the warning. A new press does.
    expect(fireEvent.keyDown(close, { key: "Enter", repeat: true })).toBe(false);
    expect(fireEvent.keyDown(close, { key: "Enter" })).toBe(true);
    expect(posts()).toHaveLength(1);
  });

  it.each<[string, number, string]>([
    ["cancel_in_progress", 409, "already running"],
    ["cancel_busy", 503, "busy with other printer work"],
    ["printer_offline", 503, "could not be reached"],
  ])("lets a new hold follow %s, with a new request id", async (code, status, words) => {
    const { posts } = core(() => problem(status, code));
    open();
    confirmByKey();
    const alert = await within(dialog()).findByRole("alert");
    expect(alert.textContent).toContain(words);
    expect(alert.textContent).toContain("Nothing was sent");
    confirmByKey();
    await waitFor(() => expect(posts()).toHaveLength(2));
    const [first, second] = posts();
    expect(first?.body.request_id).not.toBe(second?.body.request_id);
  });

  it.each<[string, number, string, string]>([
    [
      "cancel_job_changed",
      409,
      "The printer is now printing other.gcode. Nothing was sent.",
      "now printing other.gcode",
    ],
    [
      "printer_not_printing",
      409,
      "The printer is idle, not printing. Nothing was sent.",
      "idle, not printing",
    ],
    ["cancel_rejected", 502, "Klipper refused", "refused the cancel: Klipper refused"],
    ["cancel_unsupported", 409, "Bambu has no cancel", "Not cancelled: Bambu has no cancel"],
  ])("shows %s and offers no new hold", async (code, status, detail, words) => {
    const { posts } = core(() => problem(status, code, detail));
    open();
    confirmByKey();
    const alert = await within(dialog()).findByRole("alert");
    expect(alert.textContent).toContain(words);
    expect(within(dialog()).queryByRole("button", { name: "Cancel print" })).toBeNull();
    expect(within(dialog()).queryByRole("button", { name: "Keep printing" })).toBeNull();
    expect(document.activeElement).toBe(within(dialog()).getByRole("button", { name: "Close" }));
    expect(posts()).toHaveLength(1);
    expect((await axe.run(document.body, AXE)).violations).toEqual([]);
  });

  it("keeps the file it opened with when the trigger's target changes or goes away", async () => {
    const { posts } = core(() => json(receipt()));
    open();
    rerenderScreen(target({ job: { filename: "other.gcode", units: [] } }));
    rerenderScreen(null);
    expect(dialog().textContent).toContain(FILE);
    expect(dialog().textContent).not.toContain("other.gcode");
    confirmByKey();
    await screen.findByText(/Cancelled\. There is no Undo/);
    expect(posts()[0]?.body.expected_filename).toBe(FILE);
    fireEvent.click(within(dialog()).getByRole("button", { name: "Close" }));
    expect(screen.queryByRole("alertdialog")).toBeNull();
    // A new print on the printer later does not open the dialog by itself.
    rerenderScreen(target({ job: { filename: "next.gcode", units: [] } }));
    expect(screen.queryByRole("alertdialog")).toBeNull();
  });

  it("holds the dialog open while the cancel is in flight", async () => {
    let answer: (r: Response) => void = () => {};
    core(() => new Promise<Response>((resolve) => (answer = resolve)));
    open();
    confirmByKey();
    await screen.findByText("Asking Micron to cancel.");
    const keep = within(dialog()).getByRole("button", { name: "Close" });
    expect(keep.getAttribute("aria-disabled")).toBe("true");
    fireEvent.click(keep);
    fireEvent.keyDown(dialog(), { key: "Escape" });
    expect(screen.getByRole("alertdialog")).toBeTruthy();
    answer(json(receipt()));
    await screen.findByText(/Cancelled\. There is no Undo/);
  });
});

/** The reads every screen makes besides printers and Checkoff; anything else is not found. */
function otherRead(url: string) {
  if (url === "/health") return json(HEALTH);
  if (url === "/api/v2/printer-send-queue") return json({ items: [] });
  if (url === "/api/v2/tasks") return json({ tasks: [], unavailable: [] });
  return json({ title: "Not Found", status: 404 }, 404);
}

/** The composed app at `path`, reading from `fetchMock`, with no query retries. */
function renderApp(
  path: string,
  fetchMock: (url: string, init?: RequestInit) => Promise<Response>,
) {
  vi.stubGlobal("fetch", fetchMock);
  const queryClient = createQueryClient();
  queryClient.setDefaultOptions({
    queries: { ...queryClient.getDefaultOptions().queries, retry: false },
  });
  render(
    <App
      router={createMemoryRouter(routes, { initialEntries: [path] })}
      queryClient={queryClient}
    />,
  );
  return queryClient;
}

describe("GRE-2228 Cancel print outlives the print it stopped", () => {
  const job = (filename: string, state: Job["state"] = "watching"): Job => ({
    id: `job-${filename}`,
    profile_id: 2,
    printer_id: "p1",
    integration_id: "p1-host",
    filename,
    state,
    host_outcome: null,
    created_at: "2026-12-01T18:00:00.000Z",
    completed_at: null,
    applied_at: null,
    unit_count: UNITS.length,
    units: UNITS,
    resolved_unit_count: 0,
    resolved_units: [],
  });
  const IDLE: Printer["state"] = {
    execution: "idle",
    bed_clear: "needs_clearing",
    display: "bed_to_clear",
  };

  /** A core whose printer stops and whose Checkoff stops watching the moment the cancel lands. */
  function stoppingCore(path: string, answer: () => Response) {
    const state = { printers: [printer("p1", "Micron", PRINTING)], results: [job(FILE)] };
    let reads = 0;
    let readsAtPost = 0;
    const fetchMock = vi.fn(async (url: string, init?: RequestInit) => {
      if (init?.method === "POST" && url === "/api/v2/printers/p1/cancel") {
        state.printers = [printer("p1", "Micron", IDLE)];
        state.results = [job(FILE, "awaiting_verify")];
        readsAtPost = reads;
        return answer();
      }
      if (init?.method && init.method !== "GET") throw new Error(`unexpected write ${url}`);
      if (url === "/api/v2/printers") return json({ printers: state.printers });
      if (url === "/api/v2/printer-checkoff") {
        reads += 1;
        return json({ results: state.results });
      }
      return otherRead(url);
    });
    const queryClient = renderApp(path, fetchMock);
    const posts = () =>
      fetchMock.mock.calls
        .filter(([, init]) => init?.method === "POST")
        .map(([, init]) => JSON.parse(String(init?.body)) as Record<string, string>);
    return { state, queryClient, posts, rereadSincePost: () => reads > readsAtPost };
  }

  const micron = { name: "Cancel print on Micron", hidden: true };
  const SCREENS: [string, string, () => Promise<HTMLElement>][] = [
    [
      "Farm",
      "/farm",
      async () => {
        if (!screen.queryByRole("dialog", { name: "Micron" })) {
          fireEvent.click(await screen.findByRole("button", { name: "Micron" }));
        }
        return within(screen.getByRole("dialog", { name: "Micron" })).findByRole("button", micron);
      },
    ],
    ["Today", "/today", () => screen.findByRole("button", micron)],
    ["Production", "/builds/2/production", () => screen.findByRole("button", micron)],
  ];
  const OUTCOMES: [string, () => Response, RegExp][] = [
    ["a cancel receipt", () => json(receipt()), /Cancelled\. There is no Undo/],
    [
      "an unknown outcome",
      () => json(receipt({ outcome: "unknown" })),
      /will not send the cancel again/,
    ],
  ];
  const CASES = SCREENS.flatMap(([name, path, find]) =>
    OUTCOMES.map(([outcome, answer, words]) => ({ name, outcome, path, find, answer, words })),
  );

  it.each(CASES)(
    "$name keeps $outcome readable after the printer stops, and opens again only on a press",
    async ({ path, find, answer, words }) => {
      const core = stoppingCore(path, answer);
      const trigger = await find();
      await waitFor(() => expect(trigger.getAttribute("aria-disabled")).toBeNull());
      trigger.focus();
      fireEvent.click(trigger);
      confirmByKey();
      await screen.findByText(words);
      // The cancel rereads Checkoff and the printers; the print is no longer watched.
      await waitFor(() => expect(core.rereadSincePost()).toBe(true));
      await act(() => core.queryClient.refetchQueries({ queryKey: ["core"] }));
      expect(dialog().textContent).toContain(FILE);
      expect(screen.getByText(words)).toBeTruthy();
      expect((await axe.run(document.body, AXE)).violations).toEqual([]);

      fireEvent.click(within(dialog()).getByRole("button", { name: "Close" }));
      await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());

      // A new print starts: the dialog stays shut until Cancel print is pressed again.
      core.state.printers = [printer("p1", "Micron", PRINTING)];
      core.state.results = [job("next.gcode")];
      await act(() => core.queryClient.refetchQueries({ queryKey: ["core"] }));
      const again = await find();
      await waitFor(() => expect(again.getAttribute("aria-disabled")).toBeNull());
      expect(screen.queryByRole("alertdialog")).toBeNull();

      // Once open, a newer file on the printer does not change what the hold names.
      fireEvent.click(again);
      core.state.results = [job("drift.gcode")];
      await act(() => core.queryClient.refetchQueries({ queryKey: ["core"] }));
      expect(dialog().textContent).toContain("next.gcode");
      confirmByKey();
      await waitFor(() => expect(core.posts()).toHaveLength(2));
      expect(core.posts().map((b) => b.expected_filename)).toEqual([FILE, "next.gcode"]);
    },
  );
});

describe("GRE-2228 Cancel print on the screens", () => {
  const watching = (printerId: string): Job => ({
    id: `job-${printerId}`,
    profile_id: 2,
    printer_id: printerId,
    integration_id: `${printerId}-host`,
    filename: FILE,
    state: "watching",
    host_outcome: null,
    created_at: "2026-12-01T18:00:00.000Z",
    completed_at: null,
    applied_at: null,
    unit_count: UNITS.length,
    units: UNITS,
    resolved_unit_count: 0,
    resolved_units: [],
  });

  function app(path: string, printers: Printer[], results: Job[]) {
    const fetchMock = vi.fn(async (url: string, init?: RequestInit) => {
      if (init?.method === "POST" && url === "/api/v2/printers/p1/cancel") return json(receipt());
      if (init?.method && init.method !== "GET") throw new Error(`unexpected write ${url}`);
      if (url === "/api/v2/printers") return json({ printers });
      if (url === "/api/v2/printer-checkoff") return json({ results });
      return otherRead(url);
    });
    renderApp(path, fetchMock);
    return fetchMock;
  }

  it("cancels a running plate from the Production tab", async () => {
    const fetchMock = app(
      "/builds/2/production",
      [printer("p1", "Micron", PRINTING)],
      [watching("p1")],
    );
    const card = await screen.findByRole("article", { name: `Printing plate: ${FILE}` });
    const trigger = await within(card).findByRole("button", { name: "Cancel print on Micron" });
    await waitFor(() => expect(trigger.getAttribute("aria-disabled")).toBeNull());
    fireEvent.click(trigger);
    confirmByKey();
    await screen.findByText(/Cancelled\. There is no Undo/);
    expect(
      fetchMock.mock.calls.filter(([, init]) => init?.method === "POST").map(([url]) => url),
    ).toEqual(["/api/v2/printers/p1/cancel"]);
  });

  it("cancels from the Farm printer sheet, and says why on an idle printer", async () => {
    const idle = {
      ...printer("p2", "Ender", PRINTING),
      state: { ...PRINTING, execution: "idle" as const, display: "ready" as const },
    };
    app("/farm", [printer("p1", "Micron", PRINTING), idle], [watching("p1")]);
    fireEvent.click(await screen.findByRole("button", { name: "Ender" }));
    const ender = within(screen.getByRole("dialog", { name: "Ender" }));
    const off = ender.getByRole("button", { name: "Cancel print on Ender" });
    expect(off.getAttribute("aria-disabled")).toBe("true");
    expect(
      document.getElementById(off.getAttribute("aria-describedby") ?? "")?.textContent,
    ).toContain("Nothing is printing");
    fireEvent.click(ender.getByRole("button", { name: "Close" }));

    fireEvent.click(await screen.findByRole("button", { name: "Micron" }));
    const sheet = within(screen.getByRole("dialog", { name: "Micron" }));
    const trigger = sheet.getByRole("button", { name: "Cancel print on Micron" });
    await waitFor(() => expect(trigger.getAttribute("aria-disabled")).toBeNull());
    fireEvent.click(trigger);
    expect(dialog().textContent).toContain(FILE);
    expect((await axe.run(document.body, AXE)).violations).toEqual([]);
  });

  it("offers Cancel print on Tonight's running printers, disabled with the reason on Bambu", async () => {
    const bambu = {
      ...printer("p2", "X1C", PRINTING),
      integration: { id: "p2-host", kind: "bambu" as const, connection: "c0de" },
    };
    app("/today", [printer("p1", "Micron", PRINTING), bambu], [watching("p1"), watching("p2")]);
    const list = await screen.findByRole("list", { name: "Tonight's printers" });
    const micron = await within(list).findByRole("button", { name: "Cancel print on Micron" });
    await waitFor(() => expect(micron.getAttribute("aria-disabled")).toBeNull());
    const x1c = within(list).getByRole("button", { name: "Cancel print on X1C" });
    expect(x1c.getAttribute("aria-disabled")).toBe("true");
    expect(
      document.getElementById(x1c.getAttribute("aria-describedby") ?? "")?.textContent,
    ).toContain("status-only");
  });
});
