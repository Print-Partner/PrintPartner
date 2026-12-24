import { QueryClient, QueryClientProvider, useQuery } from "@tanstack/react-query";
import {
  act,
  cleanup,
  fireEvent,
  render,
  renderHook,
  screen,
  waitFor,
} from "@testing-library/react";
import axe from "axe-core";
import type { ReactNode } from "react";
import { afterEach, expect, it, vi } from "vitest";
import { createQueryClient } from "../App";
import { ConnectionOverride, OFFLINE_REASON, type ConnectionStatus } from "../frame/connection";
// Every page has these listeners.
import { newPlace } from "../frame/clickAt.test-utils";
import "../frame/press";
import { sendQueueQuery, type QueuedSend } from "../core/sendQueue";
import { forgetUndo, QueueUndoBar, spendUndo, useRecordUndo, useRequeue } from "./queueUndo";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

function offline() {
  const fetchMock = vi.fn(async () => Response.json({}, { status: 503 }));
  vi.stubGlobal("fetch", fetchMock);
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const wrapper = ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={client}>
      <ConnectionOverride status="offline">{children}</ConnectionOverride>
    </QueryClientProvider>
  );
  return { fetchMock, wrapper };
}

it("keeps Undo focusable offline with the reason, and sends nothing", async () => {
  const { fetchMock, wrapper } = offline();
  const { result } = renderHook(() => useRecordUndo(), { wrapper });
  result.current("move", { undo_token: "tok-1", version: 8 }, "Moved 1 plate to Core One 2");
  const { container } = render(<QueueUndoBar />, { wrapper });
  const undo = await screen.findByRole("button", { name: "Undo" });
  expect(undo.getAttribute("aria-disabled")).toBe("true");
  expect(undo.hasAttribute("disabled")).toBe(false);
  expect(document.getElementById(undo.getAttribute("aria-describedby")!)?.textContent).toBe(
    OFFLINE_REASON,
  );
  fireEvent.click(undo);
  fireEvent.keyDown(document.body, { key: "z", ctrlKey: true });
  expect(fetchMock).not.toHaveBeenCalled();
  expect(screen.getByRole("alert").textContent).toBe(OFFLINE_REASON);
  const results = await axe.run(container);
  expect(results.violations).toEqual([]);
});

const PLATE: QueuedSend = {
  id: "f",
  filename: "f.gcode",
  state: "error",
  profile_id: null,
  printer_id: "p1",
  start: false,
  wait_for_idle: false,
  unit_count: 1,
  created_at: null,
  updated_at: null,
  error: null,
  upload_job_id: null,
  outcome_unknown: false,
};

function Requeue({ version }: { version?: number }) {
  const { requeue, feedback } = useRequeue();
  return (
    <>
      <button type="button" onClick={() => requeue(PLATE, "Core One", version)}>
        Re-queue
      </button>
      {feedback}
    </>
  );
}

function mount(node: ReactNode, answer: (path: string) => Response | Promise<Response>) {
  const fetchMock = vi.fn(async (path: string) => answer(path));
  vi.stubGlobal("fetch", fetchMock);
  const client = createQueryClient();
  client.setDefaultOptions({ queries: { retry: false } });
  const at = (status: ConnectionStatus) => (
    <QueryClientProvider client={client}>
      <ConnectionOverride status={status}>{node}</ConnectionOverride>
    </QueryClientProvider>
  );
  const record = renderHook(() => useRecordUndo(), {
    wrapper: ({ children }) => (
      <QueryClientProvider client={client}>{children}</QueryClientProvider>
    ),
  }).result.current;
  const { rerender } = render(at("online"));
  return {
    client,
    fetchMock,
    record: (...step: Parameters<typeof record>) => act(() => void record(...step)),
    connect: (status: ConnectionStatus) => rerender(at(status)),
  };
}

it("refuses Undo and Re-queue offline, and drops the refusal once online", async () => {
  const core = mount(
    <>
      <QueueUndoBar />
      <Requeue version={7} />
    </>,
    () => Response.json({}, { status: 503 }),
  );
  core.record("move", { undo_token: "tok-1", version: 8 }, "Moved 1 plate");
  core.connect("offline");
  fireEvent.click(await screen.findByRole("button", { name: "Undo" }));
  fireEvent.click(screen.getByRole("button", { name: "Re-queue" }));
  const alerts = () => screen.queryAllByRole("alert").map((alert) => alert.textContent);
  expect(alerts()).toEqual([OFFLINE_REASON, OFFLINE_REASON]);
  core.connect("online");
  expect(alerts()).toEqual([]);
  expect(core.fetchMock).not.toHaveBeenCalled();
});

it("drops the missing-version refusal once the queue is read with a version", async () => {
  const core = mount(<Requeue />, () => Response.json({}, { status: 503 }));
  fireEvent.click(screen.getByRole("button", { name: "Re-queue" }));
  expect(screen.getByRole("alert").textContent).toContain("did not report the queue version");
  act(() => void core.client.setQueryData(sendQueueQuery.queryKey, { items: [], version: 8 }));
  await waitFor(() => expect(screen.queryByRole("alert")).toBeNull());
  expect(core.fetchMock).not.toHaveBeenCalled();
});

it("promises no Undo for a re-queue without an undo token, and shows it only until the next write", async () => {
  let version = 8;
  const core = mount(
    <>
      <QueueUndoBar />
      <Requeue version={7} />
    </>,
    (path) =>
      path.endsWith("/requeue")
        ? Response.json({ item: { ...PLATE, state: "queued" }, version, undo_token: null })
        : Response.json({ items: [], version: (version = 10) }),
  );
  fireEvent.click(screen.getByRole("button", { name: "Re-queue" }));
  const said = "f.gcode re-queued on Core One · 1 unit.";
  expect(await screen.findByText(said)).toBeTruthy();
  expect(screen.queryByText(/Ctrl\+Z/)).toBeNull();
  // A later write hides it, and undoing that write does not bring it back.
  core.record("move", { undo_token: "tok-move", version: 9 }, "Moved 1 plate");
  await waitFor(() => expect(screen.queryByText(said)).toBeNull());
  fireEvent.click(await screen.findByRole("button", { name: "Undo" }));
  await screen.findByText("Undone: Moved 1 plate");
  expect(screen.queryByText(said)).toBeNull();
  // So does a later write that changed nothing.
  fireEvent.click(screen.getByRole("button", { name: "Re-queue" }));
  expect(await screen.findByText(said)).toBeTruthy();
  core.record("move", { undo_token: null, version: 10 }, "Moved nothing");
  await waitFor(() => expect(screen.queryByText(said)).toBeNull());
});

/** A recorded move whose Undo was sent and not answered yet. */
async function undoInFlight() {
  let answer = (_: Response) => {};
  const core = mount(<QueueUndoBar />, () => new Promise((resolve) => (answer = resolve)));
  core.record("move", { undo_token: "tok-1", version: 8 }, "Moved 1 plate");
  fireEvent.click(await screen.findByRole("button", { name: "Undo" }));
  await waitFor(() => expect(core.fetchMock).toHaveBeenCalledTimes(1));
  return { ...core, answer: (response: Response) => act(async () => answer(response)) };
}

it("shows no refusal for a late Undo once a later write cleared its step", async () => {
  const core = await undoInFlight();
  core.record("move", { undo_token: null, version: 8 }, "Moved nothing");
  await core.answer(Response.json({}, { status: 500 }));
  await waitFor(() => expect(core.client.isMutating()).toBe(0));
  expect(screen.queryByRole("alert")).toBeNull();
});

it("offers a change's Undo before the queue is read again, and not once a newer queue was", async () => {
  const core = mount(<QueueUndoBar />, () => Response.json({}, { status: 503 }));
  // The cache tells its screens in a later task.
  const read = (version: number) =>
    act(async () => {
      core.client.setQueryData(sendQueueQuery.queryKey, { items: [], version });
      await new Promise((told) => setTimeout(told, 10));
    });
  await read(7);
  core.record("reorder", { undo_token: "tok-8", version: 8 }, "Moved a up");
  const undo = await screen.findByRole("button", { name: "Undo" });
  await read(8);
  undo.focus();
  expect(undo.isConnected).toBe(true);
  await read(9);
  await waitFor(() => expect(screen.queryByText(/^Last change:/)).toBeNull());
  expect(document.activeElement).toBe(screen.getByRole("group", { name: "Queue changes" }));
  fireEvent.keyDown(document.body, { key: "z", ctrlKey: true });
  await act(() => new Promise((sent) => setTimeout(sent, 20)));
  expect(core.fetchMock).not.toHaveBeenCalled();
  // Also not once that read is no longer in memory.
  await act(async () => {
    core.client.removeQueries({ queryKey: sendQueueQuery.queryKey });
    await new Promise((told) => setTimeout(told, 10));
  });
  core.connect("offline");
  expect(screen.queryByText(/^Last change:/)).toBeNull();
  // The next change made here has its own.
  core.record("reorder", { undo_token: "tok-10", version: 10 }, "Moved b up");
  expect(await screen.findByText("Last change: Moved b up")).toBeTruthy();
});

it("undoes a change once the queue was read at the version it left", async () => {
  const { undone, core } = await undoReplaced();
  await act(async () => {
    core.client.setQueryData(sendQueueQuery.queryKey, { items: [], version: 8 });
    await new Promise((told) => setTimeout(told, 10));
  });
  fireEvent.keyDown(document.body, { key: "z", ctrlKey: true });
  expect(await undone()).toEqual([{ undo_token: "tok-8" }]);
});

it("offers no Undo of a change that a lost one may have followed, whichever answer comes first", async () => {
  const core = mount(<QueueUndoBar />, () => Response.json({}, { status: 503 }));
  // Sent at version 9, so after the change that left it. That change's answer is still on its way.
  act(() => forgetUndo(core.client, 9));
  core.record("reorder", { undo_token: "tok-9", version: 9 }, "Moved a up");
  await act(() => new Promise((told) => setTimeout(told, 10)));
  expect(screen.queryByText(/^Last change:/)).toBeNull();
  // The core refuses a change sent at version 9 once there is a version 10.
  core.record("reorder", { undo_token: "tok-10", version: 10 }, "Moved b up");
  expect(await screen.findByText("Last change: Moved b up")).toBeTruthy();
});

it("keeps the Undo of a change made after signing in again when an older one fails late", async () => {
  let fail = () => {};
  const core = mount(
    <>
      <QueueUndoBar />
      <Requeue version={7} />
    </>,
    (path) =>
      path.endsWith("/requeue")
        ? new Promise((_, reject) => (fail = () => reject(new TypeError("network"))))
        : Response.json({ items: [], version: 12 }),
  );
  core.record("reorder", { undo_token: "tok-7", version: 7 }, "Moved c up");
  fireEvent.click(screen.getByRole("button", { name: "Re-queue" }));
  await waitFor(() => expect(core.fetchMock).toHaveBeenCalledTimes(1));
  // Signing out drops what the app holds.
  act(() => core.client.clear());
  cleanup();
  render(
    <QueryClientProvider client={core.client}>
      <ConnectionOverride status="online">
        <QueueUndoBar />
      </ConnectionOverride>
    </QueryClientProvider>,
  );
  core.record("reorder", { undo_token: "tok-12", version: 12 }, "Moved a up");
  await screen.findByText("Last change: Moved a up");
  await act(async () => {
    fail();
    await new Promise((told) => setTimeout(told, 20));
  });
  expect(screen.getByText("Last change: Moved a up")).toBeTruthy();
});

it("keeps a newer cached queue when an older Undo answer arrives late", async () => {
  const core = await undoInFlight();
  act(() => void core.client.setQueryData(sendQueueQuery.queryKey, { items: [], version: 10 }));
  await core.answer(Response.json({ items: [PLATE], version: 9 }));
  await screen.findByText("Undone: Moved 1 plate");
  expect(core.client.getQueryData(sendQueueQuery.queryKey)).toEqual({ items: [], version: 10 });
});

it("sends a pending Undo once, even from the bar of another screen", async () => {
  const core = await undoInFlight();
  cleanup();
  render(
    <QueryClientProvider client={core.client}>
      <ConnectionOverride status="online">
        <QueueUndoBar />
      </ConnectionOverride>
    </QueryClientProvider>,
  );
  const undo = screen.getByRole("button", { name: "Undo" });
  expect(undo.getAttribute("aria-disabled")).toBe("true");
  fireEvent.click(undo);
  fireEvent.keyDown(document.body, { key: "z", ctrlKey: true });
  expect(core.fetchMock).toHaveBeenCalledTimes(1);
});

it("keeps focus on the bar when no row or link is left to take it", async () => {
  const core = await undoInFlight();
  screen.getByRole("button", { name: "Undo" }).focus();
  await core.answer(Response.json({ items: [], version: 9 }));
  await waitFor(() =>
    expect(document.activeElement).toBe(screen.getByRole("group", { name: "Queue changes" })),
  );
});

it("reads the queue again after a re-queue made while the queue was first being read", async () => {
  function Files() {
    const queue = useQuery(sendQueueQuery);
    return <p>{queue.data?.items.map(({ id }) => id).join(" ") ?? "Loading"}</p>;
  }
  const again = { ...PLATE, id: "f2", state: "queued" as const };
  let first = (_: Response) => {};
  let reads = 0;
  mount(
    <>
      <Files />
      <Requeue version={7} />
    </>,
    (path) => {
      if (path.endsWith("/requeue"))
        return Response.json({ item: again, version: 8, undo_token: "tok-1" });
      if (path !== "/api/v2/printer-send-queue") return Response.json({}, { status: 503 });
      reads += 1;
      if (reads === 1) return new Promise((done) => (first = done));
      return Response.json({ items: [PLATE, again], version: 8 });
    },
  );
  fireEvent.click(screen.getByRole("button", { name: "Re-queue" }));
  await screen.findByText(/^f\.gcode re-queued on Core One/);
  await act(async () => first(Response.json({ items: [PLATE], version: 7 })));
  expect(await screen.findByText("f f2")).toBeTruthy();
});

it("keeps a re-queue's message when another change's token is spent, not when its own is", async () => {
  const core = mount(<Requeue version={7} />, (path) =>
    path.endsWith("/requeue")
      ? Response.json({ item: { ...PLATE, id: "f2" }, version: 8, undo_token: "tok-new" })
      : Response.json({}, { status: 503 }),
  );
  fireEvent.click(screen.getByRole("button", { name: "Re-queue" }));
  await screen.findByText(/^f\.gcode re-queued on Core One/);
  // The cache tells its screens in a later task, so wait for that before looking.
  await act(async () => {
    spendUndo(core.client, ["tok-older"]);
    await new Promise((told) => setTimeout(told, 10));
  });
  expect(screen.getByText(/^f\.gcode re-queued on Core One/)).toBeTruthy();
  act(() => spendUndo(core.client, ["tok-new"]));
  await waitFor(() => expect(screen.queryByText(/^f\.gcode re-queued/)).toBeNull());
});

/** Undo beside a "Moved a up" of token `tok-8`, and a later change that takes its place. */
async function undoReplaced() {
  const undone: unknown[] = [];
  const core = mount(<QueueUndoBar />, () => Response.json({ items: [], version: 11 }));
  core.fetchMock.mockImplementation(async (path: string, init?: RequestInit) => {
    if (path.endsWith("/undo")) undone.push(JSON.parse(String(init?.body)));
    return Response.json({ items: [], version: 11 });
  });
  core.record("reorder", { undo_token: "tok-8", version: 8 }, "Moved a up");
  const undo = await screen.findByRole("button", { name: "Undo" });
  return {
    undo,
    core,
    replace: async () => {
      core.record("move", { undo_token: "tok-9", version: 9 }, "Move 9");
      await screen.findByText("Last change: Move 9");
    },
    /** What was undone, once a request that a click started had time to go out. */
    undone: async () => {
      await act(() => new Promise((sent) => setTimeout(sent, 20)));
      return undone;
    },
  };
}

/** Lets go of Space as a browser does: the button is pressed unless the key-up is refused. */
const letGoOfSpace = (button: HTMLElement) =>
  fireEvent.keyUp(button, { key: " " }) && fireEvent.click(button, { detail: 0 });
/** The click a browser sends for `pointerId`. */
const clickBy = (button: HTMLElement, pointerId: number) =>
  fireEvent(button, new PointerEvent("click", { bubbles: true, detail: 1, pointerId }));

it.each<[string, (undo: HTMLElement) => void]>([
  ["Space", () => {}],
  ["Space that repeats", (undo) => fireEvent.keyDown(undo, { key: " ", repeat: true })],
  [
    "Space with Shift and Enter pressed later",
    (undo) => {
      for (const key of ["Shift", "Enter"]) {
        fireEvent.keyDown(undo, { key });
        fireEvent.keyUp(undo, { key });
      }
    },
  ],
  [
    "Space that lost the focus and got it back",
    (undo) => {
      fireEvent.blur(undo);
      fireEvent.focus(undo);
      fireEvent.keyDown(undo, { key: " ", repeat: true });
    },
  ],
])("undoes nothing for %s held while another change took its place", async (_name, meanwhile) => {
  const { undo, replace, undone } = await undoReplaced();
  fireEvent.keyDown(undo, { key: " " });
  await replace();
  meanwhile(undo);
  letGoOfSpace(undo);
  expect(await undone()).toEqual([]);
  fireEvent.keyDown(undo, { key: " " });
  letGoOfSpace(undo);
  expect(await undone()).toEqual([{ undo_token: "tok-9" }]);
});

it("undoes nothing for a Space that went down elsewhere", async () => {
  const { undo, undone } = await undoReplaced();
  fireEvent.keyDown(undo, { key: " ", repeat: true });
  letGoOfSpace(undo);
  expect(await undone()).toEqual([]);
});

it("undoes nothing for a pointer held while another change took its place", async () => {
  const { undo, replace, undone } = await undoReplaced();
  fireEvent.pointerDown(undo, { pointerId: 1 });
  await replace();
  // A second pointer that presses the new change, and is cancelled, does not change the first.
  fireEvent.pointerDown(undo, { pointerId: 2 });
  fireEvent.pointerCancel(undo, { pointerId: 2 });
  clickBy(undo, 1);
  expect(await undone()).toEqual([]);
  fireEvent.pointerDown(undo, { pointerId: 1 });
  clickBy(undo, 1);
  expect(await undone()).toEqual([{ undo_token: "tok-9" }]);
});

it.each<[string, (undo: HTMLElement) => void]>([
  ["", (undo) => clickBy(undo, 1)],
  [
    ", where a click does not say which pointer it is",
    (undo) => fireEvent.click(undo, { detail: 1 }),
  ],
  [
    ", also after a second pointer pressed the new one",
    (undo) => {
      fireEvent.pointerDown(undo, { pointerId: 2 });
      clickBy(undo, 1);
    },
  ],
])(
  "undoes nothing for a pointer held while Undo went away and came back%s",
  async (_name, letGo) => {
    const { undo, core, undone } = await undoReplaced();
    fireEvent.pointerDown(undo, { pointerId: 1 });
    fireEvent.keyDown(document.body, { key: "z", ctrlKey: true });
    await waitFor(() => expect(undo.isConnected).toBe(false));
    core.record("move", { undo_token: "tok-12", version: 12 }, "Move 12");
    const back = await screen.findByRole("button", { name: "Undo" });
    // The browser clicks what lies under the finger as it is lifted.
    letGo(back);
    expect(await undone()).toEqual([{ undo_token: "tok-8" }]);
    fireEvent.pointerDown(back, { pointerId: 1, clientX: newPlace() });
    clickBy(back, 1);
    expect(await undone()).toEqual([{ undo_token: "tok-8" }, { undo_token: "tok-12" }]);
  },
);

it("does not send a failed Undo again for a pointer that went down while it was running", async () => {
  let fail = (_: Response) => {};
  let sent = 0;
  const core = mount(<QueueUndoBar />, (path) => {
    if (!path.endsWith("/undo")) return Response.json({ items: [], version: 8 });
    sent += 1;
    return new Promise((done) => (fail = done));
  });
  core.record("reorder", { undo_token: "tok-8", version: 8 }, "Moved a up");
  const undo = await screen.findByRole("button", { name: "Undo" });
  fireEvent.keyDown(document.body, { key: "z", ctrlKey: true });
  await waitFor(() => expect(undo.getAttribute("aria-disabled")).toBe("true"));
  fireEvent.pointerDown(undo, { pointerId: 1 });
  fail(Response.json({}, { status: 503 }));
  await waitFor(() => expect(undo.hasAttribute("aria-disabled")).toBe(false));
  clickBy(undo, 1);
  await act(() => new Promise((time) => setTimeout(time, 20)));
  expect(sent).toBe(1);
  fireEvent.pointerDown(undo, { pointerId: 1, clientX: newPlace() });
  clickBy(undo, 1);
  await waitFor(() => expect(sent).toBe(2));
});

it("undoes nothing for a held pointer where a click does not say which pointer it is", async () => {
  const { undo, replace, undone } = await undoReplaced();
  fireEvent.pointerDown(undo);
  await replace();
  fireEvent.click(undo, { detail: 1 });
  expect(await undone()).toEqual([]);
});

it.each<[string, (undo: HTMLElement) => void]>([
  ["a pointer press that was cancelled", (undo) => fireEvent.pointerDown(undo)],
  ["a Space whose key-up went elsewhere", (undo) => fireEvent.keyDown(undo, { key: " " })],
])("takes a click without a press, as from a screen reader, after %s", async (_name, begin) => {
  const { undo, replace, undone } = await undoReplaced();
  begin(undo);
  await replace();
  fireEvent.click(undo, { detail: 0 });
  expect(await undone()).toEqual([{ undo_token: "tok-9" }]);
});
