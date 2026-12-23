import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { useState } from "react";
import { afterEach, expect, it } from "vitest";
import { Dialog } from "./Dialog";

afterEach(cleanup);

function Page() {
  const [open, setOpen] = useState(false);
  return (
    <>
      <button type="button" onClick={() => setOpen(true)}>
        Opener
      </button>
      {open && (
        <Dialog title="Box" onClose={() => setOpen(false)}>
          <button type="button" onClick={() => setOpen(false)}>
            Done
          </button>
        </Dialog>
      )}
    </>
  );
}

it("keeps a key held since the dialog closed from pressing the control that gets focus", async () => {
  render(<Page />);
  const opener = screen.getByRole("button", { name: "Opener" });
  const closeIt = async () => {
    opener.focus();
    fireEvent.click(opener);
    fireEvent.click(await screen.findByRole("button", { name: "Done" }));
    await waitFor(() => expect(document.activeElement).toBe(opener));
  };
  // `fireEvent` returns false when a handler prevented the key's own action.
  await closeIt();
  expect(fireEvent.keyDown(opener, { key: "Enter", repeat: true })).toBe(false);
  expect(fireEvent.keyDown(opener, { key: "Enter", repeat: true })).toBe(false);
  fireEvent.keyUp(opener, { key: "Enter" });
  expect(fireEvent.keyDown(opener, { key: "Enter" })).toBe(true);
  expect(fireEvent.keyDown(opener, { key: "Enter", repeat: true })).toBe(true);

  // A key first pressed after the dialog closed works from its first press.
  await closeIt();
  expect(fireEvent.keyDown(opener, { key: "ArrowDown" })).toBe(true);
  expect(fireEvent.keyDown(opener, { key: "ArrowDown", repeat: true })).toBe(true);
});
