import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { useState } from "react";
import { afterEach, expect, it, vi } from "vitest";
import { DetailSheet } from "./DetailSheet";
import { Dialog } from "./Dialog";

afterEach(() => {
  cleanup();
  fireEvent.blur(window);
  vi.useRealTimers();
});

function Page({ Box = Dialog }: { Box?: typeof Dialog | typeof DetailSheet }) {
  const [open, setOpen] = useState(false);
  return (
    <>
      <button type="button" onClick={() => setOpen(true)}>
        Opener
      </button>
      {open && (
        <Box title="Box" onClose={() => setOpen(false)}>
          <button type="button" onClick={() => setOpen(false)}>
            Done
          </button>
        </Box>
      )}
    </>
  );
}

it.each([
  ["dialog", Dialog],
  ["sheet", DetailSheet],
])(
  "keeps a key held since a %s closed from pressing the control that gets focus",
  async (_, Box) => {
    render(<Page Box={Box} />);
    const opener = screen.getByRole("button", { name: "Opener" });
    const closeIt = async () => {
      opener.focus();
      fireEvent.click(opener);
      const done = await screen.findByRole("button", { name: "Done" });
      fireEvent.keyDown(done, { key: "Shift" });
      fireEvent.keyDown(done, { key: "Enter", shiftKey: true });
      fireEvent.click(done);
      await waitFor(() => expect(document.activeElement).toBe(opener));
    };
    // `fireEvent` returns false when a handler prevented the key's own action.
    await closeIt();
    expect(fireEvent.keyDown(opener, { key: "Enter", repeat: true })).toBe(false);
    // Letting go of another key, or pressing one, does not let Enter's repeats through.
    fireEvent.keyUp(opener, { key: "Shift" });
    expect(fireEvent.keyDown(opener, { key: "ArrowDown" })).toBe(true);
    expect(fireEvent.keyDown(opener, { key: "Enter", repeat: true })).toBe(false);
    fireEvent.keyUp(opener, { key: "Enter" });
    expect(fireEvent.keyDown(opener, { key: "Enter" })).toBe(true);
    expect(fireEvent.keyDown(opener, { key: "Enter", repeat: true })).toBe(true);

    // A new press works at once, even when the window never saw the key let go.
    await closeIt();
    expect(fireEvent.keyDown(opener, { key: "Enter" })).toBe(true);
    expect(fireEvent.keyDown(opener, { key: "Enter", repeat: true })).toBe(true);

    await closeIt();
    fireEvent.blur(window);
    expect(fireEvent.keyDown(opener, { key: "Enter", repeat: true })).toBe(true);
  },
);

it("keeps a key held since before a dialog opened from acting in it or after it", async () => {
  render(<Page />);
  const opener = screen.getByRole("button", { name: "Opener" });
  opener.focus();
  fireEvent.keyDown(opener, { key: "Enter" });
  fireEvent.click(opener);
  const done = await screen.findByRole("button", { name: "Done" });
  expect(fireEvent.keyDown(done, { key: "Enter", repeat: true })).toBe(false);
  fireEvent.keyDown(done, { key: "Escape" });
  await waitFor(() => expect(document.activeElement).toBe(opener));
  expect(fireEvent.keyDown(opener, { key: "Enter", repeat: true })).toBe(false);
  fireEvent.keyUp(opener, { key: "Enter" });
});

/** One mouse click, `hold` ms from press to release. Returns false when it was stopped. */
const clickAt = (el: Element, clientX: number, hold = 0) => {
  const at = { clientX, clientY: 300, button: 0 };
  fireEvent.pointerDown(el, at);
  if (hold) vi.advanceTimersByTime(hold);
  fireEvent.pointerUp(el, at);
  return fireEvent.click(el, { ...at, detail: 1 });
};

it.each([0, 900])(
  "keeps the second click of a double click, the first held %i ms, from pressing what is under the dialog",
  async (hold) => {
    vi.useFakeTimers({
      toFake: ["performance", "setTimeout", "clearTimeout"],
      shouldAdvanceTime: true,
    });
    render(<Page />);
    const opener = screen.getByRole("button", { name: "Opener" });
    fireEvent.click(opener);
    clickAt(await screen.findByRole("button", { name: "Done" }), 100, hold);
    expect(screen.queryByRole("dialog")).toBeNull();
    vi.advanceTimersByTime(150);
    expect(clickAt(opener, 104)).toBe(false);
    expect(screen.queryByRole("dialog")).toBeNull();
    vi.advanceTimersByTime(900);
    expect(clickAt(opener, 104)).toBe(true);
    expect(screen.getByRole("dialog")).toBeTruthy();
  },
);

it("lets a click through at once elsewhere, or after a key press", async () => {
  render(<Page />);
  const opener = screen.getByRole("button", { name: "Opener" });
  fireEvent.click(opener);
  clickAt(await screen.findByRole("button", { name: "Done" }), 100);
  expect(clickAt(opener, 400)).toBe(true);
  // Opened again with the keyboard, then closed from the same place as before.
  clickAt(await screen.findByRole("button", { name: "Done" }), 100);
  fireEvent.keyDown(opener, { key: "Enter" });
  fireEvent.click(opener);
  expect(clickAt(await screen.findByRole("button", { name: "Done" }), 100)).toBe(true);
  expect(screen.queryByRole("dialog")).toBeNull();
});
