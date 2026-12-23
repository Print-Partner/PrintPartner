import { cleanup, fireEvent, renderHook } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { useScreenKey, useShortcuts } from "./useShortcuts";

afterEach(cleanup);

it("gives a screen key to the newest owner, and back when that one goes", () => {
  renderHook(() =>
    useShortcuts({
      characterKeys: true,
      dialogOpen: false,
      togglePalette: vi.fn(),
      openHelp: vi.fn(),
      go: vi.fn(),
    }),
  );
  const [older, newer] = [vi.fn(), vi.fn()];
  const first = renderHook(() => useScreenKey("f", older));
  const second = renderHook(() => useScreenKey("f", newer));
  const press = () => {
    fireEvent.keyDown(document.body, { key: "f" });
    return [older.mock.calls.length, newer.mock.calls.length];
  };
  expect(press()).toEqual([0, 1]);
  second.unmount();
  expect(press()).toEqual([1, 1]);
  first.unmount();
  expect(press()).toEqual([1, 1]);
});
