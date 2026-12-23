import { useLayoutEffect } from "react";

/**
 * How long after a press ends, or what lies under it changes, and how near it, another press is
 * still its double click. Holding a refused press this long also ends the double click.
 */
const DOUBLE_CLICK_MS = 800;
const DOUBLE_CLICK_PX = 24;

interface Press {
  x: number;
  y: number;
  /** When it went down, and when it last ended or changed what lies under it. */
  downAt: number;
  at: number;
  /** It may do nothing more, whatever else is pressed before its click. */
  refused: boolean;
  up: boolean;
  /** It is the second press of a double click, so it was refused from its start. */
  second: boolean;
}

/** Keys that are down, and those of them that may not act again until they are let go. */
const held = new Set<string>();
const spentKeys = new Set<string>();
/** Presses whose click may still come, by pointer. */
const presses = new Map<number, Press>();
/** The last pointer press, and the one whose double click may not act. */
let last: Press | null = null;
let spent: Press | null = null;

/**
 * Ends the current press: a key that is down does nothing more until it is let go, and neither
 * does the second press of a double click. A new key press, or a press elsewhere, works at once.
 * Call it when a press changes what lies under the pointer or has focus.
 */
export function endPress() {
  for (const key of held) spentKeys.add(key);
  for (const press of presses.values()) press.refused = true;
  if (last) last.at = performance.now();
  spent = last;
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

const MODIFIERS = new Set(["Shift", "Control", "Alt", "Meta"]);

/** The next press is no longer a double click. One that is already refused stays refused. */
function forgetPress() {
  last = null;
  spent = null;
}

function onKeyDown(event: KeyboardEvent) {
  const key = keyOf(event);
  held.add(key);
  if (!event.repeat) {
    spentKeys.delete(key);
    if (!MODIFIERS.has(event.key)) forgetPress();
  } else if (spentKeys.has(key)) swallow(event);
}

function onKeyUp(event: KeyboardEvent) {
  held.delete(keyOf(event));
  spentKeys.delete(keyOf(event));
}

function onPointerDown(event: PointerEvent) {
  const { clientX: x, clientY: y, pointerId } = event;
  const at = performance.now();
  const second =
    spent !== null &&
    at - spent.at <= DOUBLE_CLICK_MS &&
    Math.hypot(x - spent.x, y - spent.y) <= DOUBLE_CLICK_PX;
  // A press that ended without a click, such as a drag, gets none after this.
  for (const [id, press] of presses) if (press.up) presses.delete(id);
  last = { x, y, downAt: at, at, refused: second, up: false, second };
  presses.set(pointerId, last);
  spent = second ? last : null;
  // A hold starts, and a dialog's backdrop closes it, on the press itself.
  if (second) event.stopImmediatePropagation();
}

function onPointerUp({ pointerId }: PointerEvent) {
  const press = presses.get(pointerId);
  if (!press) return;
  press.up = true;
  press.at = performance.now();
  if (press === spent && press.second && press.at - press.downAt >= DOUBLE_CLICK_MS) spent = null;
}

/** Whether this mouse event belongs to a refused press. Not every browser says which press. */
function isRefused(event: MouseEvent) {
  const press = presses.get((event as Partial<PointerEvent>).pointerId ?? NaN);
  return press ? press.refused : [...presses.values()].some(({ refused }) => refused);
}

function onMouseDown(event: MouseEvent) {
  // A native select opens here.
  if (isRefused(event)) swallow(event);
}

function onClick(event: MouseEvent) {
  // A click made with the keyboard or by assistive technology has detail 0.
  if (event.detail === 0) return;
  if (isRefused(event)) swallow(event);
  for (const [id, press] of presses) if (press.up) presses.delete(id);
}

// One set of listeners for the page's life: a key can be down before the first dialog opens.
document.addEventListener("keydown", onKeyDown, true);
document.addEventListener("keyup", onKeyUp, true);
document.addEventListener("pointerdown", onPointerDown, true);
document.addEventListener("pointerup", onPointerUp, true);
document.addEventListener("pointercancel", ({ pointerId }) => presses.delete(pointerId), true);
document.addEventListener("mousedown", onMouseDown, true);
document.addEventListener("click", onClick, true);
window.addEventListener("blur", () => {
  held.clear();
  spentKeys.clear();
  forgetPress();
});
