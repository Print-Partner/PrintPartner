import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, renderHook, screen } from "@testing-library/react";
import axe from "axe-core";
import type { ReactNode } from "react";
import { afterEach, expect, it, vi } from "vitest";
import { ConnectionOverride, OFFLINE_REASON } from "../frame/connection";
import { QueueUndoBar, useRecordUndo, useRequeue } from "./queueUndo";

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
  result.current("move", "tok-1", "Moved 1 plate to Core One 2");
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

it("refuses Re-queue offline with the reason", () => {
  const { fetchMock, wrapper } = offline();
  const { result } = renderHook(() => useRequeue(), { wrapper });
  expect(result.current.blocked(7)).toBe(OFFLINE_REASON);
  expect(fetchMock).not.toHaveBeenCalled();
});
