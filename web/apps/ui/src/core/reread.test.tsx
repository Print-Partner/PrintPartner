import { QueryClientProvider, useQuery } from "@tanstack/react-query";
import { act, cleanup, renderHook, waitFor } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, describe, expect, it, onTestFinished, vi } from "vitest";
import { createQueryClient } from "../App";
import { ConnectionProvider, HEALTH_TIMEOUT_MS, useConnection } from "../frame/connection";
import { endRequests, fetchCore, onUnauthorized } from "./client";
import { ASKS } from "./reread";
import { writeCore } from "./rust";

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

type Held = { land: (body: unknown, status?: number) => void; lose: () => void };

/** A core that holds every request until the test answers it, by "GET /path". */
function heldCore() {
  const held: Record<string, Held[]> = {};
  vi.stubGlobal("fetch", (path: string, init?: RequestInit) => {
    const { method = "GET", signal } = init ?? {};
    return new Promise<Response>((done, fail) => {
      signal?.addEventListener("abort", () => fail(signal.reason as Error));
      (held[`${method} ${path}`] ??= []).push({
        land: (body, status = 200) => done(Response.json(body, { status })),
        lose: () => fail(new TypeError("Failed to fetch")),
      });
    });
  });
  const client = createQueryClient();
  const wrapper = ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={client}>{children}</QueryClientProvider>
  );
  const read = (path: string, method = "GET") => ({
    queryKey: ["test", path],
    queryFn: async ({ signal }: { signal: AbortSignal }) => {
      const options = { asks: method !== "GET" };
      const answer = await fetchCore(path, { method, signal }, options);
      return (await answer.json()) as string;
    },
    meta: method === "GET" ? undefined : ASKS,
    retry: false,
  });
  const show = (...query: Parameters<typeof read>) =>
    renderHook(() => useQuery(read(...query)), { wrapper });
  const asked = (request: string) => held[request]?.length ?? 0;
  const answer = (request: string, body: unknown, at = asked(request) - 1, status?: number) =>
    act(async () => held[request]![at]!.land(body, status));
  const lose = (request: string) => act(async () => held[request]!.at(-1)!.lose());
  const write = () => void fetchCore("/write", { method: "POST" }).catch(() => {});
  return { client, wrapper, read, show, asked, answer, lose, write };
}

describe("GRE-2571 a read that is under way when a write is answered", () => {
  it.each(["answered", "lost"])("starts a first read again when the write is %s", async (how) => {
    const { show, asked, answer, lose, write } = heldCore();
    const { result } = show("/a");
    write();
    expect(asked("GET /a")).toBe(1);
    if (how === "lost") await lose("POST /write");
    else await answer("POST /write", {});
    expect(asked("GET /a")).toBe(2);
    await answer("GET /a", "before", 0);
    expect(result.current.data).toBeUndefined();
    await answer("GET /a", "after");
    await waitFor(() => expect(result.current.data).toBe("after"));
    expect(asked("GET /a")).toBe(2);
  });

  it("reads nothing again when the write's answer ends the session", async () => {
    const { show, asked, answer, write } = heldCore();
    onTestFinished(onUnauthorized(() => endRequests(true)));
    onTestFinished(() => endRequests(false));
    const { result } = show("/a");
    write();
    await answer("POST /write", { status: 401 }, 0, 401);
    expect(asked("GET /a")).toBe(1);
    expect(result.current.isFetching).toBe(true);
    await answer("GET /a", "before");
    await waitFor(() => expect(result.current.data).toBe("before"));
  });

  it("lets a refresh go on, and reads once more after it", async () => {
    const { client, show, asked, answer, write } = heldCore();
    const { result } = show("/a");
    await answer("GET /a", "before");
    act(() => void client.invalidateQueries());
    expect(asked("GET /a")).toBe(2);
    write();
    await answer("POST /write", {});
    write();
    await answer("POST /write", {});
    expect(asked("GET /a")).toBe(2);
    await answer("GET /a", "still before");
    await waitFor(() => expect(asked("GET /a")).toBe(3));
    await answer("GET /a", "after");
    await waitFor(() => expect(result.current.data).toBe("after"));
    expect(asked("GET /a")).toBe(3);
  });

  it("starts a first read again only once while writes follow each other", async () => {
    const { show, asked, answer, write } = heldCore();
    const { result } = show("/a");
    for (let sent = 0; sent < 5; sent += 1) {
      write();
      await answer("POST /write", {});
    }
    expect(asked("GET /a")).toBe(2);
    await answer("GET /a", "between");
    await waitFor(() => expect(asked("GET /a")).toBe(3));
    await answer("GET /a", "after");
    await waitFor(() => expect(result.current.data).toBe("after"));
    expect(asked("GET /a")).toBe(3);
  });

  it("reads again after a first read that its screen left and came back to", async () => {
    const { read, wrapper, asked, answer, write } = heldCore();
    // The read goes on without its screen, as it does when it takes no abort signal.
    const query = { ...read("/a"), queryFn: async () => (await fetchCore("/a")).json() };
    const { result, rerender } = renderHook(
      ({ enabled }: { enabled: boolean }) => useQuery({ ...query, enabled }),
      { wrapper, initialProps: { enabled: true } },
    );
    rerender({ enabled: false });
    write();
    await answer("POST /write", {});
    expect(asked("GET /a")).toBe(1);
    rerender({ enabled: true });
    await answer("GET /a", "before", 0);
    await waitFor(() => expect(asked("GET /a")).toBe(2));
    await answer("GET /a", "after");
    await waitFor(() => expect(result.current.data).toBe("after"));
  });

  it("gives whoever waits for an ended first read the answer of the new one", async () => {
    const { client, read, show, answer, write } = heldCore();
    show("/a");
    const waited = client.fetchQuery(read("/a"));
    write();
    await answer("POST /write", {});
    await answer("GET /a", "after");
    expect(await waited).toBe("after");
  });

  it("does not repeat a request that only asks, for its own answer or for a write's", async () => {
    const { show, asked, answer, write } = heldCore();
    show("/a");
    const { result } = show("/ask", "POST");
    write();
    await answer("POST /write", {});
    expect(asked("GET /a")).toBe(2);
    await answer("POST /ask", "asked");
    await waitFor(() => expect(result.current.data).toBe("asked"));
    expect([asked("POST /ask"), asked("GET /a")]).toEqual([1, 2]);
  });

  it("leaves reads alone when a printer's address was only checked", async () => {
    const { show, asked, lose } = heldCore();
    show("/a");
    const address = { kind: "moonraker", address: "http://127.0.0.1:1" } as const;
    writeCore("probePrinter", {}, address).catch(() => {});
    await lose("POST /api/v2/printers/probe");
    expect(asked("GET /a")).toBe(1);
  });

  it("shows a core that never answers as offline on time, also after a write", async () => {
    const { client, asked, lose, write } = heldCore();
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    vi.spyOn(AbortSignal, "timeout").mockImplementation((ms) => {
      const late = new AbortController();
      setTimeout(() => late.abort(new DOMException("Timed out", "TimeoutError")), ms);
      return late.signal;
    });
    const { result } = renderHook(useConnection, {
      wrapper: ({ children }) => (
        <QueryClientProvider client={client}>
          <ConnectionProvider>{children}</ConnectionProvider>
        </QueryClientProvider>
      ),
    });
    await act(() => vi.advanceTimersByTimeAsync(1_700));
    write();
    await lose("POST /write");
    expect(asked("GET /health")).toBe(1);
    await act(() => vi.advanceTimersByTimeAsync(HEALTH_TIMEOUT_MS - 1_690));
    expect(result.current).toBe("offline");
  });
});
