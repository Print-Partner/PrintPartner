import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { useState } from "react";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { clickAt, newPlace } from "./clickAt.test-utils";
import { DetailSheet } from "./DetailSheet";
import { Dialog } from "./Dialog";
import { HoldConfirmButton } from "./HoldConfirmButton";
import { endPress, forgetClicks } from "./press";

// One clock for the file: the guard lives as long as the page, so each test starts after its time.
beforeAll(() => {
  vi.useFakeTimers({
    toFake: ["performance", "setTimeout", "clearTimeout"],
    shouldAdvanceTime: true,
  });
});
afterEach(() => {
  cleanup();
  fireEvent.blur(window);
  clickAt(document.body, -1000);
  vi.advanceTimersByTime(1000);
});
afterAll(() => vi.useRealTimers());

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

    // A new press works at once, even when the window never saw the key let go.
    await closeIt();
    expect(fireEvent.keyDown(opener, { key: "Enter" })).toBe(true);

    // Leaving the window and coming back does not let go of the key.
    await closeIt();
    fireEvent.blur(window);
    expect(fireEvent.keyDown(opener, { key: "Enter", repeat: true })).toBe(false);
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
  // Nor does Escape go on to close what is behind it.
  expect(fireEvent.keyDown(opener, { key: "Escape", repeat: true })).toBe(false);
  expect(fireEvent.keyDown(opener, { key: "Enter", repeat: true })).toBe(false);
  fireEvent.keyUp(opener, { key: "Enter" });
});

it.each([
  ["button", <button>Go</button>, false],
  ["link", <a href="/x">Go</a>, false],
  ["text field", <input aria-label="Go" />, false],
  ["text box", <textarea aria-label="Go" />, true],
])("presses a %s once however long Enter is held", (_, control, repeats) => {
  const { container } = render(control);
  const el = container.firstElementChild!;
  expect(fireEvent.keyDown(el, { key: "Enter" })).toBe(true);
  expect(fireEvent.keyDown(el, { key: "Enter", repeat: true })).toBe(repeats);
  expect(fireEvent.keyDown(el, { key: "ArrowLeft", repeat: true })).toBe(true);
});

/** A click `ms` long from press to release. */
const holdAt = (el: Element, clientX: number, ms: number) =>
  clickAt(el, clientX, () => vi.advanceTimersByTime(ms));

it.each([0, 900])(
  "keeps the second click of a double click, the first held %i ms, from pressing what is under the dialog",
  async (hold) => {
    render(<Page />);
    const opener = screen.getByRole("button", { name: "Opener" });
    fireEvent.click(opener);
    holdAt(await screen.findByRole("button", { name: "Done" }), 100, hold);
    expect(screen.queryByRole("dialog")).toBeNull();
    vi.advanceTimersByTime(150);
    expect(clickAt(opener, 104)).toBe(false);
    expect(screen.queryByRole("dialog")).toBeNull();
    vi.advanceTimersByTime(900);
    expect(clickAt(opener, 104)).toBe(true);
    expect(screen.getByRole("dialog")).toBeTruthy();
  },
);

it("lets a click through at once elsewhere", async () => {
  render(<Page />);
  const opener = screen.getByRole("button", { name: "Opener" });
  fireEvent.click(opener);
  clickAt(await screen.findByRole("button", { name: "Done" }), 100);
  expect(clickAt(opener, 400)).toBe(true);
  expect(await screen.findByRole("dialog")).toBeTruthy();
});

const at = { clientX: 100, clientY: 300, button: 0 };

it("never starts a hold with the second press of the double click that opened its sheet", async () => {
  const onConfirm = vi.fn();
  function Send() {
    const [open, setOpen] = useState(false);
    return (
      <>
        <button type="button" onClick={() => setOpen(true)}>
          Send now
        </button>
        {open && (
          <DetailSheet title="Send" onClose={() => setOpen(false)}>
            <HoldConfirmButton onConfirm={onConfirm}>Start print</HoldConfirmButton>
          </DetailSheet>
        )}
      </>
    );
  }
  render(<Send />);
  clickAt(screen.getByRole("button", { name: "Send now" }), 100);
  const start = await screen.findByRole("button", { name: "Start print" });
  vi.advanceTimersByTime(110);
  holdAt(start, 100, 875);
  expect(onConfirm).not.toHaveBeenCalled();

  // That long press ended the double click: the next hold confirms, and so does the first Enter.
  vi.advanceTimersByTime(100);
  holdAt(start, 100, 875);
  expect(onConfirm).toHaveBeenCalledTimes(1);
  fireEvent.keyDown(start, { key: "Enter" });
  fireEvent.click(start, { detail: 0 });
  expect(onConfirm).toHaveBeenCalledTimes(2);
});

it("leaves the first Enter working after a short refused press on a hold button", async () => {
  const onConfirm = vi.fn();
  render(<HoldConfirmButton onConfirm={onConfirm}>Start print</HoldConfirmButton>);
  const start = screen.getByRole("button", { name: "Start print" });
  clickAt(document.body, 100);
  endPress();
  clickAt(start, 100);
  fireEvent.keyDown(start, { key: "Enter" });
  fireEvent.click(start, { detail: 0 });
  expect(onConfirm).toHaveBeenCalledTimes(1);
});

it("keeps a double click on the opener from closing the dialog by its backdrop", async () => {
  render(<Page />);
  clickAt(screen.getByRole("button", { name: "Opener" }), 100);
  await screen.findByRole("dialog");
  // Radix starts to listen for presses outside in a timer of its own.
  await new Promise((resolve) => setTimeout(resolve, 20));
  const backdrop = document.querySelector(".pp-backdrop")!;
  clickAt(backdrop, 100);
  await new Promise((resolve) => setTimeout(resolve, 20));
  expect(screen.queryByRole("dialog")).toBeTruthy();
  clickAt(backdrop, 400);
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
});

it("stops the mouse press that would open a native select, and counts from the change", () => {
  render(<select aria-label="Build" />);
  const select = screen.getByRole("combobox");
  clickAt(document.body, 100);
  // A dialog that closes long after the press still guards the place of that press.
  vi.advanceTimersByTime(1100);
  endPress();
  vi.advanceTimersByTime(200);
  fireEvent.pointerDown(select, at);
  expect(fireEvent.mouseDown(select, at)).toBe(false);
  fireEvent.pointerUp(select, at);
  vi.advanceTimersByTime(900);
  fireEvent.pointerDown(select, at);
  expect(fireEvent.mouseDown(select, at)).toBe(true);
});

const F8 = () => fireEvent.keyDown(document.body, { key: "F8" });
const SHIFT = () => fireEvent.keyDown(document.body, { key: "Shift" });
const FINGER = () => fireEvent.pointerDown(document.body, { ...at, clientX: 400, pointerId: 9 });

it.each([
  ["a key", F8],
  ["a modifier", SHIFT],
  ["a second finger", FINGER],
])(
  "refuses the second press whatever %s does before, between or during the presses",
  (_, other) => {
    const onClick = vi.fn();
    render(<button onClick={onClick}>Send now</button>);
    const button = screen.getByRole("button");
    const one = { ...at, pointerId: 1 };
    for (const when of ["during the first", "before the change", "between", "during the second"]) {
      fireEvent.pointerDown(document.body, one);
      if (when === "during the first") other();
      fireEvent.pointerUp(document.body, one);
      fireEvent.click(document.body, { ...one, detail: 1 });
      vi.advanceTimersByTime(75);
      if (when === "before the change") other();
      fireEvent.keyUp(document.body, { key: "Shift" });
      endPress();
      if (when === "between") other();
      const onPress = vi.fn();
      button.addEventListener("pointerdown", onPress);
      fireEvent.pointerDown(button, one);
      if (when === "during the second") other();
      fireEvent.pointerUp(button, one);
      fireEvent.click(button, { ...one, detail: 1 });
      expect([when, onPress.mock.calls.length, onClick.mock.calls.length]).toEqual([when, 0, 0]);
      vi.advanceTimersByTime(900);
    }
    clickAt(button, 100);
    expect(onClick).toHaveBeenCalledTimes(1);
  },
);

it.each([
  ["a key", F8],
  ["a second finger", FINGER],
])("guards the place of a hold that %s interrupted before it closed its dialog", (_, other) => {
  render(<button>Send now</button>);
  const one = { ...at, pointerId: 1 };
  fireEvent.pointerDown(document.body, one);
  other();
  endPress();
  fireEvent.pointerUp(document.body, one);
  fireEvent.click(document.body, { ...one, detail: 1 });
  expect(clickAt(screen.getByRole("button"), 100)).toBe(false);
});

it.each([
  ["Escape", (dialog: HTMLElement) => fireEvent.keyDown(dialog, { key: "Escape" })],
  [
    // It acts when it is let go, as a click without a pointer.
    "Space",
    (dialog: HTMLElement) => {
      const done = within(dialog).getByRole("button", { name: "Done" });
      fireEvent.keyDown(done, { key: " " });
      fireEvent.keyUp(done, { key: " " });
      fireEvent.click(done, { detail: 0 });
    },
  ],
  [
    "assistive technology",
    (dialog: HTMLElement) => within(dialog).getByRole("button", { name: "Done" }).click(),
  ],
])("lets the opener be clicked at once after %s closed its dialog", async (_, close) => {
  render(<Page />);
  const opener = screen.getByRole("button", { name: "Opener" });
  clickAt(opener, 100);
  const dialog = await screen.findByRole("dialog");
  vi.advanceTimersByTime(900);
  close(dialog);
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(clickAt(opener, 100)).toBe(true);
});

it("still guards a click made with a modifier key down", () => {
  render(<button>Send now</button>);
  fireEvent.keyDown(document.body, { key: "Shift" });
  clickAt(document.body, 100);
  endPress();
  expect(clickAt(screen.getByRole("button"), 100)).toBe(false);
});

it("refuses nothing more once a refused touch is cancelled", () => {
  render(<select aria-label="Build" />);
  clickAt(document.body, 100);
  endPress();
  fireEvent.pointerDown(document.body, { ...at, pointerId: 7 });
  fireEvent.pointerCancel(document.body, { ...at, pointerId: 7 });
  expect(fireEvent.mouseDown(screen.getByRole("combobox"), { ...at, clientX: 400 })).toBe(true);
});

/** A dialog whose Save, once pressed, is replaced by a link. */
function Answers() {
  const [answered, setAnswered] = useState(false);
  return (
    <Dialog title="Box" onClose={() => {}}>
      {answered ? (
        <a href="#other">Open the other one</a>
      ) : (
        <button onClick={() => setAnswered(true)}>Save</button>
      )}
    </Dialog>
  );
}

it("refuses a double click whose button an answer moved away, until its time is up", () => {
  render(<Answers />);
  clickAt(screen.getByRole("button", { name: "Save" }), 100);
  const link = screen.getByRole("link");
  vi.advanceTimersByTime(300);
  expect(clickAt(link, 100)).toBe(false);
  expect(clickAt(link, 400)).toBe(true);
  vi.advanceTimersByTime(501);
  expect(clickAt(link, 100)).toBe(true);
});

describe("in a dialog whose buttons stay", () => {
  const places = new Map<string, number>();
  /** Lays the two buttons out, 40 px apart from `x`. */
  const layOut = (x: number) => places.set("Less", x).set("More", x + 40);
  const button = (name: string) => screen.getByRole("button", { name });
  beforeEach(() => {
    vi.spyOn(Element.prototype, "getBoundingClientRect").mockImplementation(function (
      this: Element,
    ) {
      return new DOMRect(places.get(this.textContent) ?? 0, 290, 40, 20);
    });
    layOut(80);
    render(
      <Dialog title="Box" onClose={() => {}}>
        <button>Less</button>
        <button>More</button>
      </Dialog>,
    );
  });
  afterEach(() => vi.restoreAllMocks());

  it("does not refuse another button close by when nothing moved", () => {
    clickAt(button("Less"), 110);
    expect(clickAt(button("More"), 125)).toBe(true);
  });

  it("refuses the button that new text pushed under the pointer, but not the pressed one", () => {
    clickAt(button("Less"), 100);
    layOut(40);
    expect(clickAt(button("More"), 100)).toBe(false);
    vi.advanceTimersByTime(1000);
    clickAt(button("Less"), 60);
    layOut(80);
    expect(clickAt(button("Less"), 80)).toBe(true);
  });

  const backdrop = () => document.querySelector(".pp-backdrop")!;

  it("does not refuse the button that the user scrolled there, with whatever they did", () => {
    clickAt(button("Less"), 100);
    backdrop().scrollLeft = 40;
    layOut(40);
    expect(clickAt(button("More"), 100)).toBe(true);
  });

  it("does not refuse the button that a wheel scrolled under a held pointer", () => {
    fireEvent.pointerDown(backdrop(), { ...at, clientX: 78 });
    fireEvent.wheel(backdrop());
    backdrop().scrollLeft = 10;
    layOut(70);
    fireEvent.pointerUp(backdrop(), { ...at, clientX: 78 });
    expect(fireEvent.click(button("Less"), { ...at, clientX: 78, detail: 1 })).toBe(true);
  });

  it("refuses the button that anything else scrolled under a held pointer", () => {
    fireEvent.pointerDown(backdrop(), { ...at, clientX: 78 });
    backdrop().scrollLeft = 10;
    layOut(70);
    fireEvent.pointerUp(backdrop(), { ...at, clientX: 78 });
    expect(fireEvent.click(button("Less"), { ...at, clientX: 78, detail: 1 })).toBe(false);
  });

  it("refuses the button that moved there as the dialog got too short to stay scrolled", () => {
    // Nothing has a size here, so a scroll position of 0 is all that is left.
    backdrop().scrollLeft = 40;
    clickAt(button("More"), 130);
    backdrop().scrollLeft = 0;
    layOut(120);
    expect(clickAt(button("Less"), 130)).toBe(false);
  });

  it("refuses a second tap just beside the pressed button, but not a button that stayed", () => {
    clickAt(button("Less"), 84);
    places.set("Less", 200);
    // 26 px away, and 10 px beyond the end of what was pressed.
    expect(clickAt(document.body, 130)).toBe(false);
    vi.advanceTimersByTime(1000);
    layOut(80);
    clickAt(button("Less"), 84);
    places.set("Less", 200);
    expect(clickAt(button("More"), 130)).toBe(true);
  });

  it("does not refuse a button beside the pressed one, however far from the pointer", () => {
    layOut(80);
    places.set("More", 140);
    clickAt(button("Less"), 82);
    places.set("Less", 300);
    expect(clickAt(button("More"), 143)).toBe(true);
  });

  it("refuses the button that came where a first tap was on none, but not one that was there", () => {
    clickAt(backdrop(), 75);
    layOut(35);
    expect(clickAt(button("More"), 76)).toBe(false);
    vi.advanceTimersByTime(1000);
    clickAt(backdrop(), 30);
    expect(clickAt(button("Less"), 36)).toBe(true);
    vi.advanceTimersByTime(1000);
    clickAt(backdrop(), 100);
    backdrop().scrollLeft = 40;
    layOut(-5);
    expect(clickAt(button("More"), 74)).toBe(true);
  });

  it("refuses the button that came anywhere on a tapped text, but not one that was there", () => {
    const text = screen.getByRole("heading", { name: "Box" });
    places.set("Box", 100);
    layOut(200);
    clickAt(text, 102);
    layOut(80);
    expect(clickAt(button("More"), 132)).toBe(false);
    vi.advanceTimersByTime(1000);
    clickAt(text, 102);
    expect(clickAt(button("More"), 132)).toBe(true);
  });

  it("does not refuse the button that the user scrolled to after a tap on none", () => {
    clickAt(backdrop(), 75);
    fireEvent.wheel(backdrop());
    layOut(35);
    expect(clickAt(button("More"), 76)).toBe(true);
  });

  it("guards a button that a phone gave a tap beside it", () => {
    fireEvent.pointerDown(document.body, { ...at, clientX: 75 });
    fireEvent.pointerUp(document.body, { ...at, clientX: 75 });
    expect(fireEvent.click(button("Less"), { ...at, clientX: 75, detail: 1 })).toBe(true);
    layOut(35);
    expect(clickAt(button("More"), 76)).toBe(false);
  });
});

it("ends only a press that began in the row that an answer changes, also when that is gone", () => {
  const { rerender } = render(
    <>
      <p key="row">
        <button>Remove</button>
      </p>
      <button key="filter">Printer</button>
    </>,
  );
  const remove = screen.getByRole("button", { name: "Remove" });
  const filter = screen.getByRole("button", { name: "Printer" });
  const row = remove.parentElement!;
  const answered = () => endPress(row);
  expect(clickAt(filter, newPlace(), answered)).toBe(true);
  expect(clickAt(remove, newPlace(), answered)).toBe(false);
  const space = (on: HTMLElement) => {
    fireEvent.keyDown(on, { key: " " });
    answered();
    return fireEvent.keyUp(on, { key: " " });
  };
  expect([space(filter), space(remove)]).toEqual([true, false]);
  const place = newPlace();
  clickAt(remove, place);
  rerender(<button key="filter">Printer</button>);
  vi.advanceTimersByTime(2000);
  answered();
  expect(clickAt(filter, place)).toBe(false);
});

it.each([
  ["button", false],
  ["link", true],
])("after a %s went away under a click, takes its second press: %s", (role, taken) => {
  const { rerender } = render(role === "link" ? <a href="#x">Micron</a> : <button>Micron</button>);
  const place = newPlace();
  clickAt(screen.getByRole(role), place);
  rerender(<button key="new">Remove</button>);
  vi.advanceTimersByTime(200);
  expect(clickAt(screen.getByRole("button"), place)).toBe(taken);
  vi.advanceTimersByTime(900);
  expect(clickAt(screen.getByRole("button"), place)).toBe(true);
});

it("refuses the double click of a press whose control went away before it was let go", () => {
  const { rerender } = render(<button key="micron">Send now</button>);
  const place = newPlace();
  const first = screen.getByRole("button");
  fireEvent.pointerDown(first, { ...at, clientX: place });
  rerender(<button key="trident">Send now</button>);
  fireEvent.pointerUp(document.body, { ...at, clientX: place });
  vi.advanceTimersByTime(100);
  expect(clickAt(screen.getByRole("button"), place)).toBe(false);
  vi.advanceTimersByTime(900);
  expect(clickAt(screen.getByRole("button"), place)).toBe(true);
});

it.each([
  ["was beside the finger all along", true, 330, 330],
  ["moved under the finger", false, 200, 290],
  ["moved beside the finger", false, 200, 330],
])(
  "after a finger went down on no button, one that %s takes its click: %s",
  (_, taken, from, to) => {
    render(<button>Remove</button>);
    const button = screen.getByRole("button");
    let top = from;
    button.getBoundingClientRect = () => new DOMRect(90, top, 80, 44);
    vi.advanceTimersByTime(2000);
    fireEvent.pointerDown(document.body, at);
    // The list is read again while the finger is down.
    top = to;
    fireEvent.pointerUp(document.body, at);
    // A phone hands the click to a button just beside the finger.
    expect(fireEvent.click(button, { ...at, detail: 1 })).toBe(taken);
  },
);

it("acts again 800 ms after the change, however often it is clicked meanwhile", () => {
  render(<button>Done</button>);
  const button = screen.getByRole("button");
  clickAt(button, 100);
  endPress();
  const acted = [1, 2, 3].map(() => {
    vi.advanceTimersByTime(350);
    return clickAt(button, 100);
  });
  expect(acted).toEqual([false, false, true]);
});

it.each([
  ["a middle click", { button: 1 }, 0],
  ["a drag that ended without a click", {}, 2000],
])("does not count %s as the press that made a later change", (_, how, wait) => {
  render(<button>Send now</button>);
  fireEvent.pointerDown(document.body, { ...at, ...how });
  fireEvent.pointerUp(document.body, { ...at, ...how });
  vi.advanceTimersByTime(wait);
  fireEvent.keyDown(document.body, { key: "Escape" });
  endPress();
  expect(clickAt(screen.getByRole("button"), 100)).toBe(true);
});

it.each([
  ["a swipe", fireEvent.pointerCancel],
  ["a drag", fireEvent.pointerUp],
])("does not refuse a press where %s began just before the change", (_, end) => {
  render(<button>Trident</button>);
  fireEvent.pointerDown(document.body, at);
  end(document.body, at);
  vi.advanceTimersByTime(300);
  clickAt(document.body, 400);
  endPress();
  vi.advanceTimersByTime(200);
  expect(clickAt(screen.getByRole("button"), 100)).toBe(true);
});

it.each([
  ["before the dialog opened", false],
  ["that closed another dialog", true],
])("does not refuse a press where one was made %s, after a click elsewhere", (_, changed) => {
  render(<button>Trident</button>);
  const button = screen.getByRole("button");
  clickAt(button, 100);
  if (changed) endPress();
  vi.advanceTimersByTime(200);
  clickAt(document.body, 400);
  endPress();
  vi.advanceTimersByTime(200);
  expect(clickAt(button, 100)).toBe(true);
});

it("does not refuse a press where one was made before a shortcut opened the dialog", () => {
  render(<button>Go to Settings</button>);
  clickAt(document.body, 100);
  vi.advanceTimersByTime(200);
  forgetClicks();
  endPress();
  vi.advanceTimersByTime(200);
  expect(clickAt(screen.getByRole("button"), 100)).toBe(true);
});

it("still guards a dialog's button when its answer comes just after a key or a shortcut", () => {
  const picker = render(
    <div role="dialog">
      <button>Trident</button>
    </div>,
  );
  clickAt(screen.getByRole("button"), 100);
  fireEvent.keyDown(document.body, { key: "Tab" });
  forgetClicks();
  picker.unmount();
  endPress();
  render(<button>Move up</button>);
  vi.advanceTimersByTime(200);
  expect(clickAt(screen.getByRole("button"), 100)).toBe(false);
});

it("still guards the place of a hold that changed something and was then cancelled", () => {
  render(<button>Send now</button>);
  fireEvent.pointerDown(document.body, at);
  endPress();
  fireEvent.pointerCancel(document.body, at);
  vi.advanceTimersByTime(200);
  expect(clickAt(screen.getByRole("button"), 100)).toBe(false);
});

it("does not refuse the mouse while another pointer's refused press is still down", () => {
  render(<select aria-label="Build" />);
  const select = screen.getByRole("combobox");
  clickAt(document.body, 100);
  endPress();
  // A pen whose release the window never sees.
  fireEvent.pointerDown(document.body, { ...at, pointerId: 7 });
  fireEvent.blur(window);
  const mouse = { ...at, clientX: 400, pointerId: 1 };
  fireEvent.pointerDown(select, mouse);
  expect(fireEvent.mouseDown(select, { ...at, clientX: 400 })).toBe(true);
});

it("still guards the place of a hold that closed its dialog, once the hold is let go", () => {
  render(<button>Send now</button>);
  const button = screen.getByRole("button");
  fireEvent.pointerDown(document.body, at);
  vi.advanceTimersByTime(800);
  endPress();
  vi.advanceTimersByTime(100);
  fireEvent.pointerUp(document.body, at);
  expect(fireEvent.click(button, { ...at, detail: 1 })).toBe(false);
  vi.advanceTimersByTime(150);
  expect(clickAt(button, 100)).toBe(false);
});

it("does nothing when a Space held since before a change is let go, and a hold still sees it", () => {
  const letGo = vi.fn();
  render(<button onKeyUp={letGo}>Apply</button>);
  const button = screen.getByRole("button");
  fireEvent.keyDown(button, { key: " " });
  endPress();
  // The browser clicks a button on this unless it is refused.
  expect(fireEvent.keyUp(button, { key: " " })).toBe(false);
  expect(letGo).toHaveBeenCalledOnce();
  fireEvent.keyDown(button, { key: " " });
  expect(fireEvent.keyUp(button, { key: " " })).toBe(true);
});

it("does nothing when a Space that went down on a control that was off is let go once it is on", () => {
  const { rerender } = render(<button aria-disabled>Apply</button>);
  const button = screen.getByRole("button");
  fireEvent.keyDown(button, { key: " " });
  // Still off, it may say why.
  expect(fireEvent.keyUp(button, { key: " " })).toBe(true);
  fireEvent.keyDown(button, { key: " " });
  rerender(<button>Apply</button>);
  expect(fireEvent.keyUp(button, { key: " " })).toBe(false);
  fireEvent.keyDown(button, { key: " " });
  expect(fireEvent.keyUp(button, { key: " " })).toBe(true);
});

it("does nothing when a pointer that went down on a control that was off is let go once it is on", () => {
  const { rerender } = render(<button aria-disabled>Apply</button>);
  const button = screen.getByRole("button");
  const letGo = () => {
    fireEvent.pointerUp(button, at);
    return fireEvent.click(button, { ...at, detail: 1 });
  };
  fireEvent.pointerDown(button, at);
  // Still off, it may say why.
  expect(letGo()).toBe(true);
  fireEvent.pointerDown(button, at);
  rerender(<button>Apply</button>);
  expect(letGo()).toBe(false);
  fireEvent.pointerDown(button, at);
  expect(letGo()).toBe(true);
});
