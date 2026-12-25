import { act, cleanup, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { redirectServers } from "../core/redirectServers.test-utils";
import { json } from "../core/response.test-utils";
import type { QueuedSend } from "../core/sendQueue";
import { typeOnPage } from "../frame/typedText.test-utils";
import {
  BED,
  fakeCore,
  item,
  printer,
  problem,
  READY,
  renderAt,
  writes,
} from "./sendQueueFake.test-utils";

// GRE-1524: row actions. "The simulator" in the acceptance is the fake core's request log:
// a dispatch is the only request that would reach a printer.
const dispatches = (fetchMock: ReturnType<typeof fakeCore>["fetchMock"]) =>
  writes(fetchMock).filter(([path]) => String(path).endsWith("/dispatch"));

const sentTo = (fetchMock: ReturnType<typeof fakeCore>["fetchMock"]) =>
  dispatches(fetchMock).map(([, init]) => JSON.parse(String(init!.body)) as unknown);

const row = async (filename: string) =>
  within(await screen.findByRole("group", { name: `Actions for ${filename}` }));

const MOVED = "This file moved to another printer, so this window sent nothing.";

/** The row's State cell, so a test cannot pass on another row's text. */
const stateOf = (filename: string) =>
  screen.getByText(filename).closest("tr")!.querySelectorAll("td")[4]!.textContent ?? "";

const UNKNOWN = item("lost", {
  filename: "lost.gcode",
  state: "error",
  outcome_unknown: true,
  upload_job_id: "job-7",
  error: "Printer outcome is unknown.",
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("Production row actions", () => {
  it("a Not sent row offers Send now and Remove; Remove takes it away without sending", async () => {
    const { fetchMock } = fakeCore({ items: [item("q", { filename: "waiting.gcode" })] });
    renderAt(fetchMock);
    const actions = await row("waiting.gcode");
    expect(actions.getAllByRole("button").map((b) => b.textContent)).toEqual([
      "Send now",
      "Remove",
    ]);
    fireEvent.click(actions.getByRole("button", { name: "Remove" }));
    await waitFor(() => expect(screen.queryByText("waiting.gcode")).toBeNull());
    expect(writes(fetchMock).map(([path, init]) => [path, init?.method])).toEqual([
      ["/api/v2/printer-send-queue/q", "DELETE"],
    ]);
    expect(dispatches(fetchMock)).toEqual([]);
  });

  it("a Failed row sends again only when Send now is pressed", async () => {
    const failed = item("f", { filename: "failed.gcode", state: "error", error: "Disk full" });
    const { fetchMock } = fakeCore({ items: [failed] });
    renderAt(fetchMock);
    const actions = await row("failed.gcode");
    expect(dispatches(fetchMock)).toEqual([]);
    fireEvent.click(actions.getByRole("button", { name: "Send now" }));
    await waitFor(() => expect(dispatches(fetchMock)).toHaveLength(1));
    expect(sentTo(fetchMock)).toEqual([{ printer_id: "p1", connection: null }]);
  });

  it("an Outcome unknown row offers the two answers and Remove, and no Send now", async () => {
    renderAt(fakeCore({ items: [UNKNOWN] }).fetchMock);
    const actions = await row("lost.gcode");
    const labels = actions.getAllByRole("button").map((b) => b.textContent);
    expect(labels).toEqual(["It printed", "It did not print", "Remove"]);
  });

  it.each([
    ["It did not print", false, "Failed", ["Send now", "Remove"]],
    ["It printed", true, "Sent", []],
  ])(
    "%s sends the item's job and reads back as %s, with no printer request",
    async (answer, printed, state, after) => {
      const { fetchMock } = fakeCore({ items: [UNKNOWN] });
      renderAt(fetchMock);
      fireEvent.click((await row("lost.gcode")).getByRole("button", { name: answer as string }));
      await screen.findByRole("table", { name: "Sends" });
      await waitFor(() => expect(stateOf("lost.gcode")).toMatch(new RegExp(`^${state}`)));
      const [[path, init]] = writes(fetchMock) as [[string, RequestInit]];
      expect(path).toBe("/api/v2/printer-send-queue/lost/reconcile");
      expect(JSON.parse(String(init.body))).toEqual({ printed, job_id: "job-7" });
      const buttons = screen.queryByRole("group", { name: "Actions for lost.gcode" });
      expect(
        buttons
          ? within(buttons)
              .getAllByRole("button")
              .map((b) => b.textContent)
          : [],
      ).toEqual(after);
      expect(dispatches(fetchMock)).toEqual([]);
    },
  );

  it("an answer for a send that has changed is refused; the row re-reads and says why", async () => {
    const { fetchMock, queue } = fakeCore({
      items: [UNKNOWN],
      reconcile: () => {
        queue[0]!.state = "done";
        queue[0]!.outcome_unknown = false;
        return problem(409, "send_changed", "This answer is for an earlier send of this item");
      },
    });
    renderAt(fetchMock);
    fireEvent.click((await row("lost.gcode")).getByRole("button", { name: "It did not print" }));
    expect(await screen.findByText("This answer is for an earlier send of this item")).toBeTruthy();
    await waitFor(() => expect(stateOf("lost.gcode")).toBe("Sent"));
    expect(dispatches(fetchMock)).toEqual([]);
  });

  it("neither answer is the default: no primary style, no focus, and Enter records nothing", async () => {
    const { fetchMock } = fakeCore({ items: [UNKNOWN] });
    renderAt(fetchMock);
    const actions = await row("lost.gcode");
    for (const name of ["It printed", "It did not print"]) {
      const button = actions.getByRole("button", { name });
      expect(button.className).not.toContain("pp-button-primary");
      expect(button.hasAttribute("autofocus")).toBe(false);
      expect(document.activeElement).not.toBe(button);
    }
    const tableRow = screen.getByText("lost.gcode").closest("tr")!;
    fireEvent.keyDown(tableRow, { key: "Enter" });
    fireEvent.keyDown(document.body, { key: "Enter" });
    expect(writes(fetchMock)).toEqual([]);
  });

  it("Send now on an Upload and start print row asks first, with the bed warning", async () => {
    const start = item("s", { filename: "start.gcode", start: true, wait_for_idle: true });
    const { fetchMock } = fakeCore({
      items: [start],
      printers: [printer("p1", "Micron", BED)],
    });
    renderAt(fetchMock);
    fireEvent.click((await row("start.gcode")).getByRole("button", { name: "Send now" }));
    let confirm = await screen.findByRole("dialog", { name: "Start this print?" });
    expect(within(confirm).getAllByText(/./, { selector: "p" })[0]!.textContent).toMatch(
      /bed needs clearing/,
    );
    fireEvent.click(within(confirm).getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(writes(fetchMock)).toEqual([]);
    fireEvent.click((await row("start.gcode")).getByRole("button", { name: "Send now" }));
    confirm = await screen.findByRole("dialog", { name: "Start this print?" });
    fireEvent.click(within(confirm).getByRole("button", { name: "Start print" }));
    await waitFor(() => expect(dispatches(fetchMock)).toHaveLength(1));
  });

  it("Send now on a start row reads the printer again: a print that finished since the tab opened warns", async () => {
    const printers = [printer("p1", "Micron", READY)];
    const start = item("s", { filename: "start.gcode", start: true, wait_for_idle: true });
    const { fetchMock } = fakeCore({ items: [start], printers });
    renderAt(fetchMock);
    const actions = await row("start.gcode");
    printers[0] = printer("p1", "Micron", BED);
    fireEvent.click(actions.getByRole("button", { name: "Send now" }));
    const confirm = await screen.findByRole("dialog", { name: "Start this print?" });
    expect(confirm.textContent).toMatch(/bed needs clearing/);
    expect(writes(fetchMock)).toEqual([]);
  });

  const UNREAD =
    "Print Partner could not read this printer's connection, so it sent nothing. Check the printer, then press Send now again.";

  it.each([
    ["is gone", [printer("p2", "Micron", READY)]],
    ["has no connection", [{ ...printer("p1", "Voron 2.4", READY), integration: null }]],
  ])("a start row whose printer %s asks nothing and says why", async (_, printers) => {
    const { fetchMock } = fakeCore({ items: [START], printers });
    renderAt(fetchMock);
    fireEvent.click((await row("start.gcode")).getByRole("button", { name: "Send now" }));
    expect(await screen.findByText(UNREAD)).toBeTruthy();
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(writes(fetchMock)).toEqual([]);
  });

  const TWO_PRINTERS = [printer("p1", "Voron 2.4", READY), printer("p2", "Micron", READY)];
  const START = item("s", { filename: "start.gcode", start: true, wait_for_idle: true });

  it("closes the start question when the item moves to another printer, and starts nothing", async () => {
    const { fetchMock, queue } = fakeCore({ items: [START], printers: TWO_PRINTERS });
    const { queryClient } = renderAt(fetchMock);
    fireEvent.click((await row("start.gcode")).getByRole("button", { name: "Send now" }));
    const confirm = await screen.findByRole("dialog", { name: "Start this print?" });
    expect(confirm.textContent).toContain("Voron 2.4");
    // Moved in another window; this one reads the queue again.
    queue[0]!.printer_id = "p2";
    await act(() => queryClient.invalidateQueries({ queryKey: ["core"] }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(screen.getByText(MOVED)).toBeTruthy();
    expect(dispatches(fetchMock)).toEqual([]);
    fireEvent.click((await row("start.gcode")).getByRole("button", { name: "Send now" }));
    const again = await screen.findByRole("dialog", { name: "Start this print?" });
    expect(again.textContent).toContain("Micron");
    fireEvent.click(within(again).getByRole("button", { name: "Start print" }));
    await waitFor(() => expect(sentTo(fetchMock)).toEqual([{ printer_id: "p2", connection: "p2-machine" }]));
  });

  /** Opens the start question from the keyboard; `reread` applies a change from another window. */
  async function askThenChange(items = [START]) {
    const { fetchMock, queue } = fakeCore({ items, printers: TWO_PRINTERS });
    const { queryClient } = renderAt(fetchMock);
    const group = await screen.findByRole("group", { name: "Actions for start.gcode" });
    const send = within(group).getByRole("button", { name: "Send now" });
    send.focus();
    fireEvent.click(send);
    await screen.findByRole("dialog", { name: "Start this print?" });
    const reread = async (change: Partial<QueuedSend>) => {
      Object.assign(queue.find(({ id }) => id === START.id) ?? {}, change);
      await act(() => queryClient.invalidateQueries({ queryKey: ["core"] }));
      await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
      // The sheet returns focus a moment after it closes.
      await act(() => new Promise((settled) => setTimeout(settled, 20)));
    };
    return { fetchMock, queue, reread, group };
  }

  it("keeps focus in the row when the file moved and was sent from its new printer", async () => {
    const { reread, group } = await askThenChange();
    await reread({ printer_id: "p2", state: "done" });
    expect(stateOf("start.gcode")).toBe("Sent");
    expect(group.textContent).toBe(MOVED);
    expect(document.activeElement).toBe(group);
  });

  it("does so too when it reads the move first and the send later", async () => {
    const { reread, group } = await askThenChange();
    await reread({ printer_id: "p2" });
    // Not on Send now, which is for the other printer.
    expect(document.activeElement).toBe(group);
    await reread({ state: "done" });
    expect(stateOf("start.gcode")).toBe("Sent");
    // It says nothing about sending the file again.
    expect(group.textContent).toBe(MOVED);
    expect(document.activeElement).toBe(group);
  });

  it.each([
    [
      "removed",
      { state: "cancelled" },
      "Removed",
      "This file was removed from the send queue, so this window sent nothing.",
    ],
    // A full queue drops a file at once, whether it was removed or sent.
    [
      "dropped from the queue",
      null,
      "No longer listed",
      "The send queue no longer lists this file, so it was removed or sent. This window sent nothing.",
    ],
  ] as const)("keeps the row of a file %s during the question", async (_, change, state, notice) => {
    const { fetchMock, queue, reread, group } = await askThenChange([
      item("older", { filename: "older.gcode" }),
      START,
      item("newer", { filename: "newer.gcode" }),
    ]);
    const files = () => [...group.closest("tbody")!.rows].map((row) => row.cells[0]!.textContent);
    const before = files();
    if (!change) queue.splice(1, 1);
    await reread(change ?? {});
    expect(files()).toEqual(before);
    expect(stateOf("start.gcode")).toBe(state);
    expect(group.textContent).toBe(notice);
    expect(document.activeElement).toBe(group);
    expect(dispatches(fetchMock)).toEqual([]);
  });

  it.each([
    ["sending", "No longer listed"],
    ["done", "Sent"],
    ["cancelled", "Removed"],
  ] as const)(
    "keeps what it last read of a file that was moved, was %s and then left the queue",
    async (state, shown) => {
      const { queue, reread, group } = await askThenChange([
        START,
        item("newer", { filename: "newer.gcode" }),
      ]);
      const row = group.closest("tr")!;
      queue.push(item("newest", { filename: "newest.gcode" }));
      await reread({ printer_id: "p2", state, updated_at: "2026-09-02T15:05:00Z" });
      const [file, printer, , at] = [...row.cells].map((cell) => cell.textContent);
      expect(printer).toBe(TWO_PRINTERS[1]!.name);
      queue.shift();
      await reread({});
      expect(stateOf("start.gcode")).toBe(shown);
      const [fileAfter, printerAfter, , atAfter] = [...row.cells].map((cell) => cell.textContent);
      expect([fileAfter, printerAfter, atAfter]).toEqual([file, printer, at]);
      expect([...row.closest("tbody")!.rows].indexOf(row)).toBe(2);
    },
  );

  it("hides a file that is removed once its question was cancelled", async () => {
    const { reread } = await askThenChange();
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    await reread({ state: "cancelled" });
    expect(screen.queryByText("start.gcode")).toBeNull();
  });

  it("takes no focus that the user had moved away before the button went", async () => {
    const { reread, group } = await askThenChange();
    await reread({ printer_id: "p2" });
    act(() => group.blur());
    await reread({ state: "done" });
    expect(document.activeElement).toBe(document.body);
  });

  it.each([
    ["is sent elsewhere", { state: "done" }, "This file is no longer waiting to be sent"],
    ["moves back", { printer_id: "p1" }, "This file moved to another printer"],
    ["moves back and is sent", { printer_id: "p1", state: "done" }, "This file moved"],
  ] as const)("closes a second question too, when the file %s", async (_, change, said) => {
    const { fetchMock, reread, group } = await askThenChange();
    await reread({ printer_id: "p2" });
    fireEvent.click(within(group).getByRole("button", { name: "Send now" }));
    await screen.findByRole("dialog", { name: "Start this print?" });
    expect(group.textContent).not.toContain("This file");
    await reread(change);
    expect(group.textContent).toContain(said);
    expect(document.activeElement).toBe(group);
    expect(dispatches(fetchMock)).toEqual([]);
  });

  it("sends nothing with the second click of a double click that the answer comes between", async () => {
    const upload = item("u", { filename: "upload.gcode" });
    const { fetchMock, queue } = fakeCore({ items: [upload], printers: TWO_PRINTERS });
    renderAt(fetchMock);
    const actions = await row("upload.gcode");
    const click = (name: string) => {
      const button = actions.getByRole("button", { name });
      const at = { pointerId: 1, clientX: 40, clientY: 40 };
      fireEvent.pointerDown(button, at);
      fireEvent.pointerUp(button, at);
      fireEvent.click(button, { detail: 1, ...at });
    };
    queue[0]!.printer_id = "p2";
    click("Send now");
    await screen.findByText("The core says that this file moved.");
    await waitFor(() => expect(actions.queryByText("Waiting for the core's answer.")).toBeNull());
    click("Send now");
    // The text of the answer can put Remove there instead.
    click("Remove");
    await act(() => new Promise((settled) => setTimeout(settled, 20)));
    expect(writes(fetchMock)).toHaveLength(1);
    // A click after that is a new one.
    vi.spyOn(performance, "now").mockReturnValue(performance.now() + 1000);
    click("Send now");
    await waitFor(() =>
      expect(sentTo(fetchMock)).toEqual([
        { printer_id: "p1", connection: null },
        { printer_id: "p2", connection: null },
      ]),
    );
  });

  it("sends nothing for a press or focus from before the item moved, also when it moves back", async () => {
    const upload = item("u", { filename: "upload.gcode" });
    const { fetchMock, queue } = fakeCore({ items: [upload], printers: TWO_PRINTERS });
    const { queryClient } = renderAt(fetchMock);
    const group = await screen.findByRole("group", { name: "Actions for upload.gcode" });
    const sendNow = () => within(group).getByRole("button", { name: "Send now" });
    const pressed = sendNow();
    pressed.focus();
    const move = async (to: string, name: string) => {
      queue[0]!.printer_id = to;
      await act(() => queryClient.invalidateQueries({ queryKey: ["core"] }));
      await waitFor(() => expect(group.closest("tr")!.textContent).toContain(name));
    };
    await move("p2", "Micron");
    // The browser presses the button that has focus or that the press began on. Neither is here.
    expect(pressed.isConnected).toBe(false);
    expect(document.activeElement).toBe(group);
    await move("p1", "Voron 2.4");
    expect(pressed.isConnected).toBe(false);
    fireEvent.click(sendNow());
    await waitFor(() => expect(sentTo(fetchMock)).toEqual([{ printer_id: "p1", connection: null }]));
  });

  it("starts nothing when the printer's connection changed while the question was open", async () => {
    const printers = [printer("p1", "Voron 2.4", READY)];
    const { fetchMock, queue } = fakeCore({ items: [START], printers });
    const { queryClient } = renderAt(fetchMock);
    const start = async () => {
      fireEvent.click((await row("start.gcode")).getByRole("button", { name: "Send now" }));
      return screen.findByRole("dialog", { name: "Start this print?" });
    };
    const confirm = await start();
    // Another window points the printer at another machine, and this one reads that.
    printers[0]!.integration!.connection = "other-machine";
    await act(() => queryClient.invalidateQueries({ queryKey: ["core"] }));
    fireEvent.click(within(confirm).getByRole("button", { name: "Start print" }));
    await screen.findByText("The core says that this printer's connection changed.");
    expect(sentTo(fetchMock)).toEqual([{ printer_id: "p1", connection: "p1-machine" }]);
    expect(queue[0]!.state).toBe("queued");
    // The next question is about the new machine.
    fireEvent.click(within(await start()).getByRole("button", { name: "Start print" }));
    await waitFor(() => expect(dispatches(fetchMock)).toHaveLength(2));
    expect(sentTo(fetchMock)[1]).toEqual({ printer_id: "p1", connection: "other-machine" });
  });

  it("starts nothing when the item moved before this window read the queue again", async () => {
    const { fetchMock, queue } = fakeCore({ items: [START], printers: TWO_PRINTERS });
    renderAt(fetchMock);
    fireEvent.click((await row("start.gcode")).getByRole("button", { name: "Send now" }));
    const confirm = await screen.findByRole("dialog", { name: "Start this print?" });
    queue[0]!.printer_id = "p2";
    fireEvent.click(within(confirm).getByRole("button", { name: "Start print" }));
    await screen.findByText("The core says that this file moved.");
    expect(sentTo(fetchMock)).toEqual([{ printer_id: "p1", connection: "p1-machine" }]);
    expect(queue[0]!.state).toBe("queued");
    await waitFor(() =>
      expect(screen.getByText("start.gcode").closest("tr")!.textContent).toContain("Micron"),
    );
  });

  it("Upload only Send now needs no confirmation", async () => {
    const { fetchMock } = fakeCore({ items: [item("u", { filename: "upload.gcode" })] });
    renderAt(fetchMock);
    fireEvent.click((await row("upload.gcode")).getByRole("button", { name: "Send now" }));
    await waitFor(() => expect(dispatches(fetchMock)).toHaveLength(1));
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("a refusal shows the core's reason on the row; a 5xx shows could not confirm; neither repeats", async () => {
    let answer = problem(409, "busy", "Printer is printing — wait for Idle or force dispatch");
    const { fetchMock } = fakeCore({
      items: [item("q", { filename: "busy.gcode" })],
      dispatch: () => answer,
    });
    renderAt(fetchMock);
    fireEvent.click((await row("busy.gcode")).getByRole("button", { name: "Send now" }));
    expect(await screen.findByText(/Printer is printing/)).toBeTruthy();
    answer = json(
      { type: "urn:print-partner:problem:internal", title: "Internal", status: 500 },
      500,
    );
    fireEvent.click((await row("busy.gcode")).getByRole("button", { name: "Send now" }));
    expect(await screen.findByText(/could not confirm what the core did/)).toBeTruthy();
    expect(dispatches(fetchMock)).toHaveLength(2);
  });

  it("says to look after signing in when the session ended with the press, and reads nothing", async () => {
    const { fetchMock } = fakeCore({
      items: [item("q", { filename: "busy.gcode" })],
      dispatch: () => problem(401, "unauthenticated"),
    });
    renderAt(fetchMock);
    const actions = await row("busy.gcode");
    typeOnPage();
    fetchMock.mockClear();
    fireEvent.click(actions.getByRole("button", { name: "Send now" }));
    const { textContent } = await screen.findByText(/could not confirm what the core did/);
    expect(textContent).toBe(
      "Print Partner could not confirm what the core did. After you sign in, check the send queue and the printer before you try again.",
    );
    expect(fetchMock.mock.calls.filter(([path]) => path !== "/health")).toHaveLength(1);
  });

  it("keeps an unconfirmed start on the row when Send now is pressed again after sign-out", async () => {
    const { fetchMock } = fakeCore({
      items: [item("s", { filename: "start.gcode", start: true })],
      dispatch: () => problem(401, "unauthenticated"),
    });
    renderAt(fetchMock);
    const actions = await row("start.gcode");
    typeOnPage();
    fireEvent.click(actions.getByRole("button", { name: "Send now" }));
    fireEvent.click(await screen.findByRole("button", { name: "Start print" }));
    await screen.findByText(/could not confirm what the core did/);
    fetchMock.mockClear();
    for (const name of ["Send now", "Remove"]) {
      const button = actions.getByRole("button", { name });
      await waitFor(() => expect(button.getAttribute("aria-disabled")).toBeNull());
      fireEvent.click(button);
      await act(() => new Promise((settled) => setTimeout(settled, 50)));
    }
    expect(actions.getByRole("status").textContent).toMatch(
      /could not confirm what the core did\. After you sign in, check the send queue/,
    );
    expect(fetchMock.mock.calls.filter(([path]) => path !== "/health")).toEqual([]);
  });

  /** The session ends once `path` is asked for, and every read after that is refused too. */
  const endsAt = (path: string, fetchMock: ReturnType<typeof fakeCore>["fetchMock"]) => {
    let ended = false;
    return vi.fn((asked: string, init?: RequestInit) => {
      ended ||= asked === path && armed;
      return ended && asked !== "/health"
        ? Promise.resolve(problem(401, "unauthenticated"))
        : fetchMock(asked, init);
    });
  };
  let armed = false;

  it("says to look after signing in when the read after an unclear answer ends the session", async () => {
    armed = false;
    const { fetchMock } = fakeCore({
      items: [item("q", { filename: "busy.gcode" })],
      dispatch: () => ((armed = true), json({ detail: "no" }, 500)),
    });
    renderAt(endsAt("/api/v2/printer-send-queue", fetchMock));
    const actions = await row("busy.gcode");
    typeOnPage();
    fireEvent.click(actions.getByRole("button", { name: "Send now" }));
    await screen.findByText(
      /confirm what the core did\. After you sign in, check the send queue and the printer before you try again\.$/,
    );
    expect(screen.queryByText(/This row shows what the core has/)).toBeNull();
  });

  it("asks nothing about a start when the session ended before the printer was read", async () => {
    armed = false;
    const { fetchMock } = fakeCore({
      items: [item("s", { filename: "start.gcode", start: true })],
    });
    renderAt(endsAt("/api/v2/printers", fetchMock));
    const actions = await row("start.gcode");
    typeOnPage();
    armed = true;
    fireEvent.click(actions.getByRole("button", { name: "Send now" }));
    await screen.findByText("You were signed out, so nothing was sent.");
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(dispatches(fetchMock)).toEqual([]);
  });

  it("one write at a time: the row's buttons are off while its write is in flight", async () => {
    let release: (r: Response) => void = () => {};
    const { fetchMock } = fakeCore({
      items: [item("q", { filename: "slow.gcode" })],
      dispatch: () => new Promise<Response>((resolve) => (release = resolve)),
    });
    renderAt(fetchMock);
    fireEvent.click((await row("slow.gcode")).getByRole("button", { name: "Send now" }));
    const actions = await row("slow.gcode");
    await waitFor(() =>
      expect(actions.getByRole("button", { name: "Send now" }).getAttribute("aria-disabled")).toBe(
        "true",
      ),
    );
    expect(actions.getByText("Waiting for the core's answer.")).toBeTruthy();
    fireEvent.click(actions.getByRole("button", { name: "Send now" }));
    fireEvent.click(actions.getByRole("button", { name: "Remove" }));
    expect(writes(fetchMock)).toHaveLength(1);
    release(problem(409, "busy", "Busy"));
    expect(await screen.findByText("Busy")).toBeTruthy();
  });

  it("Sending and Sent rows offer nothing", async () => {
    renderAt(
      fakeCore({
        items: [
          item("a", { filename: "sending.gcode", state: "sending", upload_job_id: "j" }),
          item("b", { filename: "sent.gcode", state: "done", upload_job_id: "j2" }),
        ],
      }).fetchMock,
    );
    await screen.findByRole("table", { name: "Sends" });
    expect(screen.queryByRole("group", { name: /^Actions for/ })).toBeNull();
  });
});

describe("Production row actions: a redirected Send now", () => {
  const waiting = item("q", { filename: "redirect.gcode" });
  let servers: Awaited<ReturnType<typeof redirectServers>>;
  beforeAll(async () => {
    servers = await redirectServers({ item: { ...waiting, state: "sending" }, job_id: "job-1" });
  });
  afterAll(() => servers.close());

  it.each([307, 308] as const)(
    "a %i reaches the core once, is not followed, and the row says it could not confirm",
    async (status) => {
      servers.redirectWith(status);
      const { fetchMock } = fakeCore({ items: [waiting] });
      const page = vi.fn(async (path: string, init?: RequestInit) =>
        path.endsWith("/dispatch") ? servers.forward(path, init) : fetchMock(path, init),
      );
      renderAt(page);
      fireEvent.click((await row("redirect.gcode")).getByRole("button", { name: "Send now" }));
      expect(await screen.findByText(/could not confirm what the core did/)).toBeTruthy();
      expect(servers.first).toEqual(["POST /api/v2/printer-send-queue/q/dispatch"]);
      expect(servers.destination).toEqual([]);
    },
  );

  it("a redirected queue reload after a redirected Send now is not followed and never shows Sent", async () => {
    const queueServers = await redirectServers({ items: [{ ...waiting, state: "done" }] });
    try {
      queueServers.redirectWith(307);
      const { fetchMock } = fakeCore({ items: [waiting] });
      let afterDispatch = false;
      renderAt(
        vi.fn(async (path: string, init?: RequestInit) => {
          if (path.endsWith("/dispatch")) {
            afterDispatch = true;
            return queueServers.forward(path, init);
          }
          if (afterDispatch && path === "/api/v2/printer-send-queue")
            return queueServers.forward(path, init);
          return fetchMock(path, init);
        }),
      );
      fireEvent.click((await row("redirect.gcode")).getByRole("button", { name: "Send now" }));
      expect(await screen.findByText(/could not confirm what the core did/)).toBeTruthy();
      expect(await screen.findByText(/Could not refresh Production\./)).toBeTruthy();
      expect(stateOf("redirect.gcode")).toBe("Not sent");
      expect(queueServers.first).toEqual([
        "POST /api/v2/printer-send-queue/q/dispatch",
        "GET /api/v2/printer-send-queue",
      ]);
      expect(queueServers.destination).toEqual([]);
    } finally {
      await queueServers.close();
    }
  });
});
