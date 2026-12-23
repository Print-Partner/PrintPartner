import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { useState } from "react";
import { afterEach, expect, it, vi } from "vitest";
import { DetailSheet } from "./DetailSheet";
import { Dialog } from "./Dialog";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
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

const clickAt = (el: Element, clientX: number) => {
  const at = { clientX, clientY: 300, button: 0 };
  fireEvent.pointerDown(el, at);
  return fireEvent.click(el, { ...at, detail: 1 });
};

it("keeps the second click of a double click from pressing what is under the dialog", async () => {
  vi.useFakeTimers({
    toFake: ["performance", "setTimeout", "clearTimeout"],
    shouldAdvanceTime: true,
  });
  render(<Page />);
  const opener = screen.getByRole("button", { name: "Opener" });
  fireEvent.click(opener);
  clickAt(await screen.findByRole("button", { name: "Done" }), 100);
  expect(screen.queryByRole("dialog")).toBeNull();
  vi.advanceTimersByTime(150);
  expect(clickAt(opener, 104)).toBe(false);
  expect(screen.queryByRole("dialog")).toBeNull();
  // Elsewhere, or later, a click works.
  expect(clickAt(opener, 400)).toBe(true);
  fireEvent.keyDown(document.body, { key: "Escape" });
  vi.advanceTimersByTime(700);
  expect(clickAt(opener, 100)).toBe(true);
});

it("leaves no listener behind once the press is over", async () => {
  vi.useFakeTimers({
    toFake: ["performance", "setTimeout", "clearTimeout"],
    shouldAdvanceTime: true,
  });
  const live = new Set<AbortSignal>();
  const add = document.addEventListener.bind(document);
  vi.spyOn(document, "addEventListener").mockImplementation(
    (type: string, run: EventListenerOrEventListenerObject, options?: unknown) => {
      const signal = (options as AddEventListenerOptions | undefined)?.signal;
      if (signal) live.add(signal);
      add(type, run, options as AddEventListenerOptions);
    },
  );
  render(<Page />);
  for (let n = 0; n < 6; n += 1) {
    fireEvent.click(await screen.findByRole("button", { name: "Opener" }));
    clickAt(await screen.findByRole("button", { name: "Done" }), 100 * n);
  }
  expect(live.size).toBe(6);
  vi.advanceTimersByTime(700);
  expect([...live].filter((signal) => !signal.aborted)).toHaveLength(0);
});
