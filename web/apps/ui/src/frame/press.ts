import { useLayoutEffect } from "react";

/**
 * How long after a press ends, and how near it, another press is still its double click. So is
 * one anywhere on the control it was on: two taps of a finger can be further apart than this.
 */
const DOUBLE_CLICK_MS = 800;
const DOUBLE_CLICK_PX = 24;

interface Press {
  id: number;
  x: number;
  y: number;
  /** The control that it was on, if any, and the part of the window that this took up. */
  on: Element | null;
  area: DOMRect | null;
  /** The control in a dialog that it was on, if any, and where that was laid out. */
  control: Element | null;
  place: string | null;
  /** When it went down or, after that, up. */
  at: number;
  up: boolean;
  /** Its click may still come. */
  pending: boolean;
  /** It may do nothing more. */
  refused: boolean;
  /** It went down on a control that was off, which may be on when it is let go. */
  off: boolean;
  /** Until when another press here may do nothing. */
  guarded: number;
}

/** Keys that are down, and those of them that may not act again until they are let go. */
const held = new Set<string>();
const spentKeys = new Set<string>();
/** The last press, and those before it whose double click or click may still come. */
let presses: Press[] = [];
/** The press that went down or up last. Its mouse events come next, and they do not name it. */
let last: Press | null = null;
/** A key or assistive technology was used since then, so it may be what makes the next change. */
let keyed = false;

const isOff = (target: EventTarget | null) =>
  target instanceof Element && target.closest("[aria-disabled=true]") !== null;

type Point = Pick<Press, "x" | "y">;
const isInside = ({ left, right, top, bottom }: DOMRect, { x, y }: Point) =>
  x > left && x < right && y > top && y < bottom;
const near = (press: Press, at: Point) =>
  Math.hypot(press.x - at.x, press.y - at.y) <= DOUBLE_CLICK_PX ||
  (press.area !== null && isInside(press.area, at));

/** Its click has come, or never will, so there is nothing left to refuse. */
function settle(press: Press) {
  press.pending = false;
  press.refused = false;
}

/** Settles a press that made no click. Only one that already changed something is still kept. */
function endedUnused(press: Press, now: number) {
  settle(press);
  return now <= press.guarded;
}

/**
 * Ends the current press: a key that is down does nothing more until it is let go, and neither
 * does the second press of a double click. A new key press, or a press elsewhere, works at once.
 * Call it when a press changes what lies under the pointer or has focus. A dialog's opening and
 * closing do that by themselves. In a dialog, a double click whose control moved away is refused
 * without it; a control that turns into another one, or that an answer may replace late, needs it.
 *
 * The press that made the change is guarded from now on, because the change may come long after
 * it. Any other is guarded for as long as a double click of it can last, whichever input made the
 * change. Neither time starts again for a refused press, so a guard always ends by itself.
 */
export function endPress() {
  const now = performance.now();
  for (const key of held) spentKeys.add(key);
  for (const press of presses) {
    // It was let go too long ago for a click to follow, as after a drag.
    if (press.up && now > press.at + DOUBLE_CLICK_MS) settle(press);
    if (press.pending) press.refused = true;
    const from = press.pending || (press === last && !keyed) ? now : press.at;
    press.guarded = Math.max(press.guarded, from + DOUBLE_CLICK_MS);
  }
}

/**
 * Forgets the page's clicks before a shortcut that opens a dialog, so a click in it works at once.
 * Only the shortcut may say so: at any other key, a click's late answer can be what makes the
 * change. A click on a control in a dialog stays, because its answer may still close that dialog.
 */
export function forgetClicks() {
  const now = performance.now();
  presses = presses.filter((press) => press.pending || press.control || now <= press.guarded);
}

/** Keeps the press that opens or closes a dialog on its own side of it. */
export function useDialogPress() {
  useLayoutEffect(() => {
    endPress();
    return endPress;
  }, []);
}

const keyOf = (event: KeyboardEvent) => event.code || event.key.toLowerCase();

/** Radix listens on the document too, so the listeners after ours must not run either. */
function swallow(event: Event) {
  event.preventDefault();
  event.stopImmediatePropagation();
}

/** A held Enter presses a button or link, or submits a form, once. In a text box it adds lines. */
const pressesAgain = ({ key, isComposing, target }: KeyboardEvent) =>
  key === "Enter" &&
  !isComposing &&
  !(target instanceof HTMLElement && (target.isContentEditable || target.matches("textarea")));

/** Space went down on a control that was off. It may be on when Space is let go. */
let spaceOnOff = false;

function onKeyDown(event: KeyboardEvent) {
  const key = keyOf(event);
  held.add(key);
  if (!event.repeat) {
    spentKeys.delete(key);
    if (event.key === " ") spaceOnOff = isOff(event.target);
    keyed = true;
  } else if (spentKeys.has(key) || pressesAgain(event)) swallow(event);
}

function onKeyUp(event: KeyboardEvent) {
  // Space presses a button when it is let go. A hold still has to see that, to stop.
  if (event.key === " ") {
    const turnedOn = spaceOnOff && !isOff(event.target);
    if (turnedOn || spentKeys.has(keyOf(event))) event.preventDefault();
  }
  held.delete(keyOf(event));
  spentKeys.delete(keyOf(event));
}

const CONTROL = "button, a, input, select, textarea, label, summary, [role=option]";

const controlAt = (target: EventTarget | null) =>
  target instanceof Element ? target.closest(CONTROL) : null;
const inDialog = (control: Element | null) =>
  control?.closest("[role=dialog], [role=alertdialog]") ? control : null;

/**
 * Whether a finger went down on one control and its click comes to another, which took its place
 * in between, as when a list is read again. A mouse makes no such click. A label hands its click
 * to its own field, which is neither a button nor a link.
 */
function isRetargeted({ on }: Press, target: EventTarget | null) {
  const clicked = controlAt(target);
  return on !== null && clicked !== null && clicked !== on && clicked.matches("button, a");
}

/** Where an element is laid out, which scrolling does not change. */
function placeOf(element: Element) {
  let { left, top } = element.getBoundingClientRect();
  for (let above = element.parentElement; above; above = above.parentElement) {
    left += above.scrollLeft;
    top += above.scrollTop;
  }
  return `${Math.round(left)} ${Math.round(top)}`;
}

/** A press in a dialog put something else where its control was, as when an answer shows a link. */
function movedAway({ x, y, at, control, place }: Press, now: number, pressed: Element | null) {
  if (!control || control === pressed || now > at + DOUBLE_CLICK_MS) return false;
  if (!control.isConnected) return true;
  if (placeOf(control) === place) return false;
  const { left, right, top, bottom } = control.getBoundingClientRect();
  return x < left || x > right || y < top || y > bottom;
}

function onPointerDown(event: PointerEvent) {
  // The other buttons press no control, and no click follows them.
  if (event.button > 0) return;
  const { clientX: x, clientY: y, pointerId: id } = event;
  const now = performance.now();
  const on = controlAt(event.target);
  const area = on?.getBoundingClientRect() ?? null;
  const control = inDialog(on);
  const refused = presses.some(
    (press) => near(press, { x, y }) && (now <= press.guarded || movedAway(press, now, control)),
  );
  const place = control && placeOf(control);
  const off = isOff(event.target);
  const starts = { at: now, up: false, pending: true, guarded: 0 };
  last = { id, x, y, on, area, control, place, refused, off, ...starts };
  keyed = false;
  presses = presses.filter((press) => {
    // It ended without a click, as a drag does, and gets none after this.
    if (press.up && press.pending) return endedUnused(press, now);
    return press.pending || now <= Math.max(press.guarded, press.at + DOUBLE_CLICK_MS);
  });
  presses.push(last);
  // A hold starts, and a dialog's backdrop closes it, on the press itself.
  if (refused) event.stopImmediatePropagation();
}

/** The press this pointer makes now. */
const pressOf = (id: number) => presses.findLast((press) => press.pending && press.id === id);

function onPointerUp({ pointerId }: PointerEvent) {
  const press = pressOf(pointerId);
  if (!press) return;
  press.up = true;
  press.at = performance.now();
  if (press.guarded) press.guarded = press.at + DOUBLE_CLICK_MS;
  last = press;
  keyed = false;
}

function onPointerCancel({ pointerId }: PointerEvent) {
  // The browser took it over, most often to scroll.
  const press = pressOf(pointerId);
  if (press && !endedUnused(press, performance.now())) {
    presses = presses.filter((other) => other !== press);
  }
}

function onMouseDown(event: MouseEvent) {
  // A native select opens here.
  if (last?.refused) swallow(event);
}

function onClick(event: MouseEvent) {
  // A click made with the keyboard or by assistive technology has detail 0.
  if (event.detail === 0) {
    keyed = true;
    return;
  }
  // Not every browser says which press a click belongs to.
  const { pointerId } = event as Partial<PointerEvent>;
  const press = pointerId === undefined ? last : pressOf(pointerId);
  if (press && (press.refused || (press.off && !isOff(event.target)))) swallow(event);
  else if (press && isRetargeted(press, event.target)) swallow(event);
  for (const press of presses) if (press.up) settle(press);
  // Nobody clicks elsewhere within a double click, so this ends that of every other place. A
  // second finger or a key makes no such click.
  if (press) presses = presses.filter((other) => other.pending || near(other, press));
}

// One set of listeners for the page's life: a key can be down before the first dialog opens.
document.addEventListener("keydown", onKeyDown, true);
document.addEventListener("keyup", onKeyUp, true);
document.addEventListener("pointerdown", onPointerDown, true);
document.addEventListener("pointerup", onPointerUp, true);
document.addEventListener("pointercancel", onPointerCancel, true);
document.addEventListener("mousedown", onMouseDown, true);
document.addEventListener("click", onClick, true);
window.addEventListener("blur", () => {
  // The window may never see these end. A key it misses needs nothing: only its repeats are
  // refused, and a new press of it comes before those.
  for (const press of presses) press.up = true;
});
