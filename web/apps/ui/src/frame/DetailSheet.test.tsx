import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import axe from "axe-core";
import { useState } from "react";
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { ConnectionOverride, OFFLINE_REASON, type ConnectionStatus } from "./connection";
import { DetailSheet } from "./DetailSheet";
import { HoldConfirmButton } from "./HoldConfirmButton";

function Harness({
  status = "online",
  onConfirm = () => {},
}: {
  status?: ConnectionStatus;
  onConfirm?: () => void;
}) {
  const [open, setOpen] = useState(false);
  return (
    <ConnectionOverride status={status}>
      <main>
        <h1>Farm</h1>
        <button type="button" onClick={() => setOpen(true)}>
          Open details
        </button>
        {open && (
          <DetailSheet title="Synthetic printer" onClose={() => setOpen(false)}>
            <p>Idle, bed clear.</p>
            <HoldConfirmButton onConfirm={onConfirm}>Start print</HoldConfirmButton>
          </DetailSheet>
        )}
      </main>
    </ConnectionOverride>
  );
}

function openSheet(props: Parameters<typeof Harness>[0] = {}) {
  const view = render(<Harness {...props} />);
  const opener = screen.getByRole("button", { name: "Open details" });
  opener.focus();
  fireEvent.click(opener);
  return {
    opener,
    sheet: screen.getByRole("dialog", { name: "Synthetic printer" }),
    rerender: (next: Parameters<typeof Harness>[0]) => view.rerender(<Harness {...next} />),
  };
}

afterEach(cleanup);

describe("DetailSheet", () => {
  it("traps focus inside the sheet and hides the page behind it", () => {
    const { opener, sheet } = openSheet();
    expect(sheet.contains(document.activeElement)).toBe(true);
    // Radix hides everything outside the sheet from assistive technology.
    expect(screen.queryByRole("button", { name: "Open details" })).toBeNull();
    expect(opener.closest("[aria-hidden='true']")).not.toBeNull();
    expect(within(sheet).getByRole("button", { name: "Close" })).toBeTruthy();
  });

  it("closes on Escape and returns focus to what opened it", async () => {
    const { opener, sheet } = openSheet();
    fireEvent.keyDown(sheet, { key: "Escape" });
    expect(screen.queryByRole("dialog")).toBeNull();
    await waitFor(() => expect(document.activeElement).toBe(opener));
  });

  it("closes on a downward swipe of the handle, not on a short drag, and returns focus", async () => {
    const { opener, sheet } = openSheet();
    const handle = within(sheet).getByTestId("sheet-handle");
    fireEvent.pointerDown(handle, { clientY: 100, pointerId: 1 });
    fireEvent.pointerMove(handle, { clientY: 130, pointerId: 1 });
    fireEvent.pointerUp(handle, { clientY: 130, pointerId: 1 });
    expect(screen.getByRole("dialog", { name: "Synthetic printer" })).toBeTruthy();

    fireEvent.pointerDown(handle, { clientY: 100, pointerId: 1 });
    fireEvent.pointerMove(handle, { clientY: 160, pointerId: 1 });
    expect(sheet.style.transform).toBe("translateY(60px)");
    fireEvent.pointerUp(handle, { clientY: 200, pointerId: 1 });
    expect(screen.queryByRole("dialog")).toBeNull();
    await waitFor(() => expect(document.activeElement).toBe(opener));
  });

  it("says it is offline", () => {
    const { sheet } = openSheet({ status: "offline" });
    expect(within(sheet).getByRole("note").textContent).toContain("Offline.");
  });

  it("has no axe violations while open", async () => {
    openSheet();
    const results = await axe.run(document.body, {
      runOnly: { type: "tag", values: ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22a", "wcag22aa"] },
      rules: { "color-contrast": { enabled: false } },
    });
    expect(results.violations).toEqual([]);
  });
});

describe("HoldConfirmButton", () => {
  // One clock: the next test's first press is not the second click of this one's.
  beforeAll(() => {
    vi.useFakeTimers();
  });
  afterEach(() => {
    cleanup();
    // One test never lets its press go.
    fireEvent.blur(window);
    fireEvent.pointerDown(document.body, { clientX: -1000 });
    fireEvent.pointerUp(document.body, { clientX: -1000 });
    vi.advanceTimersByTime(1000);
  });
  afterAll(() => {
    vi.useRealTimers();
  });

  const holdButton = () => screen.getByRole("button", { name: "Start print" });

  it("confirms once after a pointer holds it, and not when released early", () => {
    const onConfirm = vi.fn();
    openSheet({ onConfirm });
    const button = holdButton();

    fireEvent.pointerDown(button, { button: 0, pointerId: 1 });
    act(() => vi.advanceTimersByTime(300));
    fireEvent.pointerUp(button, { pointerId: 1 });
    fireEvent.click(button, { detail: 1 });
    act(() => vi.advanceTimersByTime(2000));
    expect(onConfirm).not.toHaveBeenCalled();

    fireEvent.pointerDown(button, { button: 0, pointerId: 1 });
    expect(button.getAttribute("data-holding")).toBe("true");
    act(() => vi.advanceTimersByTime(799));
    expect(onConfirm).not.toHaveBeenCalled();
    act(() => vi.advanceTimersByTime(1));
    expect(onConfirm).toHaveBeenCalledTimes(1);
    fireEvent.pointerUp(button, { pointerId: 1 });
    fireEvent.click(button, { detail: 1 });
    expect(onConfirm).toHaveBeenCalledTimes(1);
  });

  it("confirms at once from the keyboard or assistive technology, and says how", () => {
    const onConfirm = vi.fn();
    openSheet({ onConfirm });
    const button = holdButton();
    const hint = document.getElementById(button.getAttribute("aria-describedby") ?? "");
    expect(hint?.textContent).toBe("Press and hold, or press Enter.");
    // Enter and Space activate a button as a click with no pointer (detail 0).
    fireEvent.click(button, { detail: 0 });
    expect(onConfirm).toHaveBeenCalledTimes(1);
  });

  it("is aria-disabled with the offline reason, and neither a hold nor a key confirms", () => {
    const onConfirm = vi.fn();
    openSheet({ status: "offline", onConfirm });
    const button = holdButton();
    expect(button.getAttribute("aria-disabled")).toBe("true");
    expect(document.getElementById(button.getAttribute("aria-describedby") ?? "")?.textContent)
      .toBe(OFFLINE_REASON);
    fireEvent.pointerDown(button, { button: 0, pointerId: 1 });
    act(() => vi.advanceTimersByTime(2000));
    fireEvent.click(button, { detail: 0 });
    expect(onConfirm).not.toHaveBeenCalled();
  });

  it("ignores a second pointer, so releasing the first early cancels the only hold", () => {
    const onConfirm = vi.fn();
    openSheet({ onConfirm });
    const button = holdButton();
    fireEvent.pointerDown(button, { button: 0, pointerId: 1 });
    act(() => vi.advanceTimersByTime(200));
    fireEvent.pointerDown(button, { button: 0, pointerId: 2 });
    act(() => vi.advanceTimersByTime(200));
    // The second finger lifting does not end the first finger's hold.
    fireEvent.pointerUp(button, { pointerId: 2 });
    expect(button.getAttribute("data-holding")).toBe("true");
    fireEvent.pointerUp(button, { pointerId: 1 });
    fireEvent.click(button, { detail: 1 });
    act(() => vi.advanceTimersByTime(2000));
    expect(onConfirm).not.toHaveBeenCalled();
    expect(button.getAttribute("data-holding")).toBeNull();
  });

  it("cancels a hold when a second finger goes down elsewhere, as on its way to Cancel", () => {
    const onConfirm = vi.fn();
    openSheet({ onConfirm });
    const button = holdButton();
    fireEvent.pointerDown(button, { button: 0, pointerId: 1 });
    act(() => vi.advanceTimersByTime(700));
    fireEvent.pointerDown(screen.getByRole("button", { name: "Close" }), { pointerId: 2 });
    expect(button.getAttribute("data-holding")).toBeNull();
    act(() => vi.advanceTimersByTime(2000));
    fireEvent.pointerUp(button, { pointerId: 1 });
    expect(onConfirm).not.toHaveBeenCalled();
    fireEvent.click(button, { detail: 0 });
    expect(onConfirm).toHaveBeenCalledTimes(1);
  });

  it("cancels a hold for a second finger whose own press is refused as a double tap", () => {
    const onConfirm = vi.fn();
    render(<Harness onConfirm={onConfirm} />);
    const opener = screen.getByRole("button", { name: "Open details" });
    const tap = { pointerId: 1, clientX: 100 };
    fireEvent.pointerDown(opener, tap);
    fireEvent.pointerUp(opener, tap);
    fireEvent.click(opener, { clientX: 100, detail: 1 });
    act(() => vi.advanceTimersByTime(170));
    fireEvent.pointerDown(holdButton(), { button: 0, pointerId: 2, clientX: 500 });
    act(() => vi.advanceTimersByTime(350));
    const close = screen.getByRole("button", { name: "Close" });
    const second = { pointerId: 3, clientX: 100 };
    fireEvent.pointerDown(close, second);
    fireEvent.pointerUp(close, second);
    fireEvent.click(close, { clientX: 100, detail: 1 });
    act(() => vi.advanceTimersByTime(2000));
    expect(onConfirm).not.toHaveBeenCalled();
    // That press still does nothing else.
    expect(close.isConnected).toBe(true);
  });

  it("cancels a hold when Print Partner goes offline mid-hold", () => {
    const onConfirm = vi.fn();
    const { rerender } = openSheet({ onConfirm });
    fireEvent.pointerDown(holdButton(), { button: 0, pointerId: 1 });
    act(() => vi.advanceTimersByTime(400));
    rerender({ status: "offline", onConfirm });
    act(() => vi.advanceTimersByTime(2000));
    expect(onConfirm).not.toHaveBeenCalled();
    const button = holdButton();
    expect(button.getAttribute("data-holding")).toBeNull();
    expect(button.getAttribute("aria-disabled")).toBe("true");

    // Back online, the keyboard confirms at once: nothing from the dropped hold lingers.
    rerender({ status: "online", onConfirm });
    fireEvent.click(holdButton(), { detail: 0 });
    expect(onConfirm).toHaveBeenCalledTimes(1);
  });

  it.each([
    ["pointerLeave", fireEvent.pointerLeave],
    ["pointerCancel", fireEvent.pointerCancel],
  ] as const)("still confirms from the keyboard after a hold ends by %s", (_, end) => {
    const onConfirm = vi.fn();
    openSheet({ onConfirm });
    const button = holdButton();
    fireEvent.pointerDown(button, { button: 0, pointerId: 1 });
    act(() => vi.advanceTimersByTime(300));
    end(button, { pointerId: 1 });
    act(() => vi.advanceTimersByTime(2000));
    expect(onConfirm).not.toHaveBeenCalled();
    fireEvent.click(button, { detail: 0 });
    expect(onConfirm).toHaveBeenCalledTimes(1);
  });

  it("cancels a hold when the button loses focus", () => {
    const onConfirm = vi.fn();
    openSheet({ onConfirm });
    const button = holdButton();
    fireEvent.pointerDown(button, { button: 0, pointerId: 1 });
    act(() => vi.advanceTimersByTime(300));
    fireEvent.blur(button);
    act(() => vi.advanceTimersByTime(2000));
    expect(onConfirm).not.toHaveBeenCalled();
    expect(button.getAttribute("data-holding")).toBeNull();
    fireEvent.click(button, { detail: 0 });
    expect(onConfirm).toHaveBeenCalledTimes(1);
  });
});
