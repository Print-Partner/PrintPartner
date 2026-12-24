import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import {
  MutationObserver,
  QueryClient,
  QueryObserver,
  focusManager,
  onlineManager,
} from "@tanstack/react-query";
import { createMemoryRouter } from "react-router";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App, createQueryClient } from "./App";
import { shouldRetryManualBurst } from "./builds/BuildCheckoff";
import { shouldRetryRestoreDraft } from "./builds/BuildHistory";
import { shouldRetryAcceptDraft, shouldRetryDraftWrite } from "./builds/BuildPlan";
import { shouldRetryReconcile } from "./builds/PlanReconcile";
import { PLAN_HELP } from "./builds/planCopy";
import { CoreError, RedirectedRead, RedirectedWrite } from "./core/client";
import { RequestContractError } from "./core/rust";
import { sendQueueQuery } from "./core/sendQueue";
import { clickAt } from "./frame/clickAt.test-utils";
import { HEALTH_TIMEOUT_MS } from "./frame/connection";
import { SEQUENCE_MS } from "./frame/useShortcuts";
import { routes } from "./routes";
import { shouldRetryBurstUndo } from "./screen/BurstUndo";
import { integrationsQuery } from "./settings/connections";
import { retryLostSend } from "./today/TodayScreen";

const coreJson = () => new Response("{}", { headers: { "content-type": "application/json" } });

function renderAt(path: string, fetchImpl = vi.fn().mockResolvedValue(coreJson())) {
  vi.stubGlobal("fetch", fetchImpl);
  const router = createMemoryRouter(routes, { initialEntries: [path] });
  render(<App router={router} queryClient={createQueryClient()} />);
  return { router, fetchMock: fetchImpl, path: () => router.state.location.pathname };
}

const press = (key: string, init: KeyboardEventInit = {}, target: Element = document.body) =>
  act(() => void fireEvent.keyDown(target, { key, ...init }));
const heading = () => screen.getByRole("heading", { level: 1 }).textContent;

afterEach(() => {
  cleanup();
  onlineManager.setOnline(true);
  vi.restoreAllMocks();
  localStorage.clear();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe("App frame", () => {
  it("opens on Today and reports a reachable core", async () => {
    const { fetchMock, path } = renderAt("/");
    expect(path()).toBe("/today");
    expect(heading()).toBe("Today");
    expect(await screen.findByText("Core reachable")).toBeTruthy();
    expect(fetchMock).toHaveBeenCalledWith(
      "/health",
      expect.objectContaining({ credentials: "same-origin" }),
    );
  });

  it.each(["/nope/nothing", "/states/__proto__", "/states/constructor", "/states/toString"])(
    "shows Not found inside the frame for %s",
    (address) => {
      renderAt(address);
      expect(heading()).toBe("Not found");
      expect(screen.getByRole("navigation", { name: "Main" })).toBeTruthy();
    },
  );

  it("keeps a pulse line slot that shows no false zeros", () => {
    renderAt("/today");
    expect(screen.getByRole("region", { name: "Printer pulse" }).textContent).toBe(
      "Printer counts not loaded",
    );
  });
});

describe("FRM-01 rail and G shortcuts", () => {
  it("lists the destinations in order with their shortcuts", () => {
    renderAt("/today");
    const links = within(screen.getByRole("navigation", { name: "Main" })).getAllByRole("link");
    expect(links.map((l) => l.textContent)).toEqual([
      "TodayG T",
      "BuildsG B",
      "FarmG F",
      "ScheduleG S",
      "LibraryG L",
      "SettingsG ,",
      "BoardG N",
    ]);
    expect(links[0].getAttribute("aria-current")).toBe("page");
  });

  it.each([
    ["t", "/today", "Today"],
    ["b", "/builds", "Builds"],
    ["f", "/farm", "Farm"],
    ["s", "/schedule", "Schedule"],
    ["l", "/library", "Library"],
    [",", "/settings", "Settings"],
    ["n", "/board", "Board"],
  ])("G then %s goes to %s", (key, to, title) => {
    const { path } = renderAt(key === "t" ? "/settings" : "/today");
    press("g");
    press(key);
    expect(path()).toBe(to);
    expect(heading()).toBe(title);
  });

  it("ignores the second key after the sequence window", () => {
    vi.useFakeTimers({ toFake: ["performance", "setTimeout", "setInterval", "Date"] });
    const { path } = renderAt("/today");
    press("g");
    act(() => vi.advanceTimersByTime(SEQUENCE_MS + 1));
    press("b");
    expect(path()).toBe("/today");
  });

  it("ignores shortcuts typed into a text field", () => {
    const { path } = renderAt("/today");
    const field = document.body.appendChild(document.createElement("input"));
    press("g", {}, field);
    press("b", {}, field);
    press("?", {}, field);
    expect(path()).toBe("/today");
    expect(screen.queryByRole("dialog")).toBeNull();
    field.remove();
  });
});

describe("FRM-02 palette and shortcut list by keyboard", () => {
  it.each([{ ctrlKey: true }, { metaKey: true }])(
    "%o K toggles the palette with focus in it",
    (mod) => {
      renderAt("/today");
      press("k", mod);
      const dialog = screen.getByRole("dialog", { name: "Command palette" });
      expect(document.activeElement).toBe(within(dialog).getByRole("combobox"));
      press("k", mod, document.activeElement!);
      expect(screen.queryByRole("dialog")).toBeNull();
    },
  );

  it("runs a command clicked where the page was clicked just before", () => {
    const { path } = renderAt("/today");
    clickAt(document.body, 700);
    press("k", { ctrlKey: true });
    clickAt(screen.getByRole("option", { name: /Go to Farm/ }), 700);
    expect(path()).toBe("/farm");
  });

  it("with no match, says so, names what to try, and Clear search lists every command", () => {
    renderAt("/today");
    press("k", { ctrlKey: true });
    const input = screen.getByRole("combobox");
    const all = screen.getAllByRole("option").length;
    fireEvent.change(input, { target: { value: "zzz" } });
    expect(screen.queryAllByRole("option")).toHaveLength(0);
    const status = screen.getByText(/No command matches/).closest("[role=status]")!;
    expect(status.textContent).toContain("No command matches “zzz”.");
    expect(status.textContent).toContain("Try a screen name such as Builds or Library");
    clickAt(within(status as HTMLElement).getByRole("button", { name: "Clear search" }));
    // A double click does not run the command that comes back in its place.
    expect(clickAt(screen.getAllByRole("option")[0]!)).toBe(false);
    expect(screen.getAllByRole("option")).toHaveLength(all);
    expect(document.activeElement).toBe(input);
  });

  it("filters, moves with arrows, scrolls the active option into view and runs with Enter", () => {
    const scroll = vi.spyOn(Element.prototype, "scrollIntoView");
    const { path } = renderAt("/today");
    press("k", { ctrlKey: true });
    const input = screen.getByRole("combobox");
    fireEvent.change(input, { target: { value: "go to" } });
    expect(screen.getAllByRole("option")).toHaveLength(7);
    press("ArrowDown", {}, input);
    press("ArrowDown", {}, input);
    const active = document.getElementById(input.getAttribute("aria-activedescendant")!);
    expect(active?.textContent).toBe("Go to FarmG F");
    expect(active?.getAttribute("aria-selected")).toBe("true");
    expect(scroll.mock.contexts.at(-1)).toBe(active);
    // Keys that commit an IME composition stay with the IME.
    press("ArrowDown", { isComposing: true }, input);
    press("Enter", { isComposing: true }, input);
    expect(input.getAttribute("aria-activedescendant")).toBe(active?.id);
    expect(path()).toBe("/today");
    press("Enter", {}, input);
    expect(path()).toBe("/farm");
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("closes on Escape and returns focus to where it was", async () => {
    renderAt("/today");
    const opener = screen.getByRole("button", { name: /Commands/ });
    opener.focus();
    press("k", { ctrlKey: true }, opener);
    // Escape during IME composition belongs to the composition.
    press("Escape", { isComposing: true }, screen.getByRole("combobox"));
    expect(screen.getByRole("dialog")).toBeTruthy();
    press("Escape", {}, screen.getByRole("combobox"));
    expect(screen.queryByRole("dialog")).toBeNull();
    await waitFor(() => expect(document.activeElement).toBe(opener));
  });

  it("? lists every shortcut and blocks shortcuts behind it", () => {
    const { path } = renderAt("/today");
    press("?");
    const dialog = screen.getByRole("dialog", { name: "Help" });
    const keys = within(dialog)
      .getAllByRole("row")
      .slice(1)
      .map((r) => r.querySelector("kbd")?.textContent);
    expect(keys).toEqual([
      "G T",
      "G B",
      "G F",
      "G S",
      "G L",
      "G ,",
      "G N",
      "Cmd/Ctrl K",
      "F",
      "?",
      "Esc",
    ]);
    expect(within(dialog).getByRole("heading", { name: "Keyboard shortcuts" })).toBeTruthy();
    expect(dialog.contains(document.activeElement)).toBe(true);
    press("g", {}, document.activeElement!);
    press("b", {}, document.activeElement!);
    expect(path()).toBe("/today");
    fireEvent.click(within(dialog).getByRole("button", { name: "Close" }));
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("? explains that drafts save on their own, Accept applies them, and Accept snapshots first", () => {
    renderAt("/today");
    press("?");
    const dialog = screen.getByRole("dialog", { name: "Help" });
    const plan = within(dialog).getByRole("region", { name: "Plan changes" });
    const items = within(plan)
      .getAllByRole("listitem")
      .map((li) => li.textContent);
    expect(items).toEqual([...PLAN_HELP]);
    expect(items.join(" ")).toMatch(/save to a draft as you make them/);
    expect(items.join(" ")).toMatch(/does not change until you accept/);
    expect(items.join(" ")).toMatch(
      /Accept first saves a snapshot of the accepted Plan it replaces/,
    );
  });

  it("pulls focus back when it leaves the dialog, as Shift+Tab from the panel does", () => {
    renderAt("/today");
    press("?");
    const dialog = screen.getByRole("dialog", { name: "Help" });
    act(() => dialog.focus());
    press("Tab", { shiftKey: true }, dialog);
    // jsdom does not move focus on Tab; move it outside the way the browser would.
    act(() => document.querySelector<HTMLElement>(".pp-rail-link")!.focus());
    expect(dialog.contains(document.activeElement)).toBe(true);
  });
});

describe("FRM-05 single-key shortcuts can be turned off (WCAG 2.1.4)", () => {
  it("turns them off from the palette, keeps Cmd/Ctrl+K, and remembers the choice", () => {
    const { path } = renderAt("/today");
    press("k", { ctrlKey: true });
    const input = screen.getByRole("combobox");
    fireEvent.change(input, { target: { value: "single-key" } });
    press("Enter", {}, input);
    expect(localStorage.getItem("pp.characterShortcuts")).toBe("off");
    press("g");
    press("b");
    press("?");
    expect(path()).toBe("/today");
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(document.querySelector(".pp-rail kbd")).toBeNull();
    press("k", { ctrlKey: true });
    expect(screen.getByRole("dialog", { name: "Command palette" })).toBeTruthy();
    cleanup();
    renderAt("/today");
    press("g");
    press("b");
    expect(heading()).toBe("Today");
  });

  it("turns them back on from the shortcut list", () => {
    localStorage.setItem("pp.characterShortcuts", "off");
    const { path } = renderAt("/today");
    fireEvent.click(screen.getByRole("button", { name: /Commands/ }));
    const input = screen.getByRole("combobox");
    fireEvent.change(input, { target: { value: "show keyboard" } });
    press("Enter", {}, input);
    const toggle = screen.getByRole("checkbox", { name: /Single-key shortcuts/ });
    expect((toggle as HTMLInputElement).checked).toBe(false);
    fireEvent.click(toggle);
    fireEvent.click(screen.getByRole("button", { name: "Close" }));
    press("g");
    press("b");
    expect(path()).toBe("/builds");
    expect(localStorage.getItem("pp.characterShortcuts")).toBe("on");
  });

  it("stays on when storage throws", () => {
    vi.spyOn(Storage.prototype, "getItem").mockImplementation(() => {
      throw new DOMException("blocked", "SecurityError");
    });
    const { path } = renderAt("/today");
    press("g");
    press("b");
    expect(path()).toBe("/builds");
  });
});

describe("FRM-04 offline frame", () => {
  it("says Offline and shows the offline state when the core does not answer", async () => {
    renderAt("/builds", vi.fn().mockRejectedValue(new TypeError("Failed to fetch")));
    expect(await screen.findByText("Offline")).toBeTruthy();
    const section = screen.getByRole("heading", { name: "Builds" }).closest("section")!;
    expect(section.dataset.state).toBe("offline");
    expect(within(section).getByRole("status").textContent).toContain("cannot reach its core");
    press("g"); // navigation keeps working offline
    press("l");
    expect(heading()).toBe("Library");
  });

  it("treats a /health answer with every module unreadable as online", async () => {
    const modules = ["farm", "spoolman", "orders", "bambu", "assembly_tracking"].map((module) => ({
      state: "off",
      module,
      reason: "setting_unreadable",
    }));
    const degraded = new Response(JSON.stringify({ ok: true, modules }), {
      status: 200,
      headers: { "content-type": "application/json" },
    });
    renderAt("/builds", vi.fn().mockResolvedValue(degraded));
    expect(await screen.findByText("Core reachable")).toBeTruthy();
    expect(screen.queryByText("Offline")).toBeNull();
    const section = screen.getByRole("heading", { name: "Builds" }).closest("section")!;
    expect(section.dataset.state).not.toBe("offline");
  });

  it("the offline sample state takes the header with it, and leaving it restores the probe", async () => {
    const { router } = renderAt("/states/offline");
    expect(await screen.findByText("Offline")).toBeTruthy();
    expect(screen.queryByText("Core reachable")).toBeNull();
    expect(
      screen.getByRole("button", { name: "Record a print" }).getAttribute("aria-disabled"),
    ).toBe("true");
    await act(() => router.navigate("/today"));
    expect(await screen.findByText("Core reachable")).toBeTruthy();
  });

  it("stays offline, with changes disabled, through failed and hanging recovery probes", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    // A probe that never settles: the 4 s deadline is out of the picture here.
    vi.spyOn(AbortSignal, "timeout").mockImplementation(() => new AbortController().signal);
    const probes = vi
      .fn()
      .mockRejectedValueOnce(new TypeError("Failed to fetch"))
      .mockRejectedValueOnce(new TypeError("Failed to fetch"))
      .mockImplementation(() => new Promise(() => {}));
    renderAt("/states/ready", probes);
    const expectOffline = () => {
      expect(document.querySelector(".pp-connection")?.textContent).toBe("Offline");
      const button = screen.getByRole("button", { name: "Record a print" });
      expect(button.getAttribute("aria-disabled")).toBe("true");
    };
    await screen.findByText("Offline");
    expectOffline();
    for (const calls of [2, 3]) {
      await act(() => vi.advanceTimersByTimeAsync(5_000));
      expect(probes).toHaveBeenCalledTimes(calls);
      expectOffline();
    }
  });

  it("keeps probing while the browser reports no network", async () => {
    onlineManager.setOnline(false);
    renderAt("/today", vi.fn().mockRejectedValue(new TypeError("Failed to fetch")));
    expect(await screen.findByText("Offline")).toBeTruthy();
  });

  it("counts a core that never answers as offline after the timeout", async () => {
    const timeout = vi.spyOn(AbortSignal, "timeout").mockImplementation(() => AbortSignal.abort());
    const hang = vi.fn((_: string, init: RequestInit) => {
      return new Promise<Response>((_, reject) => {
        if (init.signal?.aborted) reject(init.signal.reason);
        init.signal?.addEventListener("abort", () => reject(init.signal?.reason));
      });
    });
    renderAt("/today", hang);
    expect(await screen.findByText("Offline")).toBeTruthy();
    expect(timeout).toHaveBeenCalledWith(HEALTH_TIMEOUT_MS);
  });
});

describe("the app's QueryClient", () => {
  const send = (mutationFn: () => Promise<string>) =>
    new MutationObserver(createQueryClient(), {
      mutationFn,
      retry: () => true,
      retryDelay: 0,
      networkMode: "always",
    }).mutate();

  // A core on this computer answers while the network is down.
  it("reads the core while the browser reports no network", async () => {
    onlineManager.setOnline(false);
    const { fetchMock } = renderAt("/builds");
    await waitFor(() => expect(fetchMock).toHaveBeenCalledWith("/api/v2/plans", expect.anything()));
  });

  it("reads again when the browser's network is back", async () => {
    const queryFn = vi.fn(async () => "read");
    const client = createQueryClient();
    client.mount();
    const observer = new QueryObserver(client, { queryKey: ["test"], queryFn });
    const unsubscribe = observer.subscribe(() => {});
    await waitFor(() => expect(observer.getCurrentResult().data).toBe("read"));
    onlineManager.setOnline(false);
    onlineManager.setOnline(true);
    await waitFor(() => expect(queryFn).toHaveBeenCalledTimes(2));
    unsubscribe();
    client.unmount();
  });

  it("reads again on reconnect while a change is still unanswered", async () => {
    const queryFn = vi.fn(async () => "read");
    const client = createQueryClient();
    client.mount();
    const read = new QueryObserver(client, { queryKey: ["test"], queryFn });
    const stop = read.subscribe(() => {});
    await waitFor(() => expect(queryFn).toHaveBeenCalledTimes(1));
    void new MutationObserver(client, { mutationFn: () => new Promise(() => {}) }).mutate();
    onlineManager.setOnline(false);
    onlineManager.setOnline(true);
    await waitFor(() => expect(queryFn).toHaveBeenCalledTimes(2));
    stop();
    client.unmount();
  });

  it("sends a change at once or fails it, and never holds it for a reconnect", async () => {
    onlineManager.setOnline(false);
    const mutationFn = vi.fn(() => Promise.reject(new TypeError("Failed to fetch")));
    const client = createQueryClient();
    client.mount();
    const observer = new MutationObserver(client, { mutationFn });
    await expect(observer.mutate()).rejects.toThrow("Failed to fetch");
    onlineManager.setOnline(true);
    await new Promise((settled) => setTimeout(settled, 20));
    client.unmount();
    expect(mutationFn).toHaveBeenCalledTimes(1);
  });

  it("ends the retries of a change while the window is hidden, and sends nothing once it is back", async () => {
    const mutationFn = vi.fn(() => Promise.reject(new TypeError("Failed to fetch")));
    const client = createQueryClient();
    client.mount();
    const observer = new MutationObserver(client, { mutationFn, retry: 1, retryDelay: 0 });
    try {
      focusManager.setFocused(false);
      await expect(observer.mutate()).rejects.toThrow("Failed to fetch");
      expect(mutationFn).toHaveBeenCalledTimes(2);
      focusManager.setFocused(true);
      await new Promise((settled) => setTimeout(settled, 20));
      expect(mutationFn).toHaveBeenCalledTimes(2);
    } finally {
      focusManager.setFocused(undefined);
      client.unmount();
    }
  });

  it("waits a second and then two between the tries of a change", async () => {
    vi.useFakeTimers();
    try {
      const mutationFn = vi.fn(() => Promise.reject(new TypeError("Failed to fetch")));
      const observer = new MutationObserver(createQueryClient(), { mutationFn, retry: 2 });
      const sent = observer.mutate().catch((error: Error) => error.message);
      const tries: number[] = [];
      for (const wait of [900, 200, 1800, 200]) {
        await vi.advanceTimersByTimeAsync(wait);
        tries.push(mutationFn.mock.calls.length);
      }
      expect(tries).toEqual([1, 2, 2, 3]);
      expect(await sent).toBe("Failed to fetch");
    } finally {
      vi.useRealTimers();
    }
  });

  it.each([
    ["a try", 100],
    ["the time between two", 600],
  ])("does not send a change again when the computer slept during %s", async (_, slept) => {
    vi.useFakeTimers();
    try {
      const mutationFn = vi.fn(
        () =>
          new Promise((_, lose) => setTimeout(() => lose(new TypeError("Failed to fetch")), 500)),
      );
      const observer = new MutationObserver(createQueryClient(), { mutationFn, retry: 2 });
      const sent = observer.mutate().catch((error: Error) => error.message);
      await vi.advanceTimersByTimeAsync(slept);
      vi.setSystemTime(Date.now() + 120_000);
      await vi.advanceTimersByTimeAsync(5_000);
      expect(await sent).toBe("Failed to fetch");
      expect(mutationFn).toHaveBeenCalledTimes(1);
    } finally {
      vi.useRealTimers();
    }
  });

  it("never retries a RedirectedWrite", async () => {
    const mutationFn = vi.fn(() =>
      Promise.reject(new RedirectedWrite("POST", "/api/v2/plans", 307)),
    );
    await expect(send(mutationFn)).rejects.toBeInstanceOf(RedirectedWrite);
    expect(mutationFn).toHaveBeenCalledTimes(1);
  });

  it("still retries a lost answer as the mutation says", async () => {
    const mutationFn = vi
      .fn<() => Promise<string>>()
      .mockRejectedValueOnce(new TypeError("Failed to fetch"))
      .mockRejectedValueOnce(new TypeError("Failed to fetch"))
      .mockResolvedValue("receipt");
    await expect(send(mutationFn)).resolves.toBe("receipt");
    expect(mutationFn).toHaveBeenCalledTimes(3);
  });

  it("never retries a RedirectedRead", async () => {
    const queryFn = vi.fn(() =>
      Promise.reject(new RedirectedRead("GET", "/api/v2/integrations", 302)),
    );
    const observer = new QueryObserver(createQueryClient(), {
      queryKey: ["test", "redirected-read"],
      queryFn,
      retryDelay: 0,
      networkMode: "always",
    });
    const unsubscribe = observer.subscribe(() => {});
    await waitFor(() => expect(observer.getCurrentResult().status).toBe("error"));
    unsubscribe();
    expect(observer.getCurrentResult().error).toBeInstanceOf(RedirectedRead);
    expect(queryFn).toHaveBeenCalledTimes(1);
  });
});

describe("direct mutation retry predicates", () => {
  const redirect307 = new RedirectedWrite("POST", "/api/v2/plans", 307);
  const redirect308 = new RedirectedWrite("PUT", "/api/v2/plans/2/drafts/header", 308);
  const networkLost = new TypeError("Failed to fetch");
  const core503 = new CoreError(503, "/api/v2/plans", "Service unavailable");
  const core409 = new CoreError(409, "/api/v2/plans", "Conflict");
  const invalidRequest = new RequestContractError("/api/v2/plans");

  it.each([
    ["BuildCheckoff record", shouldRetryManualBurst, "lost"],
    ["TodayScreen confirm/undo", retryLostSend, "lost"],
    ["BurstUndo", shouldRetryBurstUndo, "lost"],
    ["BuildHistory restore", shouldRetryRestoreDraft, "lost"],
    ["BuildPlan draft write", shouldRetryDraftWrite, "resend"],
    ["BuildPlan accept", shouldRetryAcceptDraft, "resend"],
    ["PlanReconcile", shouldRetryReconcile, "resend"],
  ] as const)(
    "%s retry predicate rejects RedirectedWrite directly even on a plain QueryClient",
    async (_label, predicate, kind) => {
      expect(predicate(0, redirect307)).toBe(false);
      expect(predicate(0, redirect308)).toBe(false);
      expect(predicate(0, networkLost)).toBe(true);
      expect(predicate(2, networkLost)).toBe(false);
      expect(predicate(0, core503)).toBe(kind === "resend");
      expect(predicate(0, core409)).toBe(false);
      expect(predicate(0, invalidRequest)).toBe(false);

      const plainClient = new QueryClient();
      const mutationFn = vi.fn(() => Promise.reject(redirect307));
      await expect(
        new MutationObserver(plainClient, {
          mutationFn,
          retry: predicate,
          retryDelay: 0,
          networkMode: "always",
        }).mutate(),
      ).rejects.toBeInstanceOf(RedirectedWrite);
      expect(mutationFn).toHaveBeenCalledTimes(1);
    },
  );
});

describe("direct read query retry predicates", () => {
  it.each([
    ["sendQueueQuery", sendQueueQuery, "/api/v2/printer-send-queue"],
    ["integrationsQuery", integrationsQuery, "/api/v2/integrations"],
  ] as const)(
    "%s rejects RedirectedRead directly on a plain QueryClient (1 fetch, 0 retries)",
    async (_label, query, expectedPath) => {
      const fetchMock = vi.fn(() =>
        Promise.resolve(new Response(null, { status: 302, headers: { location: "/elsewhere" } })),
      );
      vi.stubGlobal("fetch", fetchMock);
      const plainClient = new QueryClient();
      const observer = new QueryObserver<unknown>(plainClient, {
        queryKey: query.queryKey,
        queryFn: ({ signal }) => query.queryFn({ signal }),
        retry: query.retry,
        retryDelay: 0,
        networkMode: "always",
      });
      const unsubscribe = observer.subscribe(() => {});
      await waitFor(() => expect(observer.getCurrentResult().status).toBe("error"));
      unsubscribe();
      expect(observer.getCurrentResult().error).toBeInstanceOf(RedirectedRead);
      expect(fetchMock).toHaveBeenCalledTimes(1);
      expect(fetchMock.mock.calls[0]).toEqual([
        expectedPath,
        expect.objectContaining({ credentials: "same-origin", redirect: "manual" }),
      ]);
    },
  );
});
