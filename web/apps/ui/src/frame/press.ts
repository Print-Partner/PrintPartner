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
  at: number;
}

/** Keys that are down, and those of them that may not act again until they are let go. */
const held = new Set<string>();
const spentKeys = new Set<string>();
/** The last pointer press, and the one whose double click may not act. */
let press: Press | null = null;
let spentPress: Press | null = null;
/** Whether the last press may do nothing more, and whether it was refused from its start. */
let pressIsSpent = false;
let refusedAt: number | null = null;

/**
 * Ends the current press: a key that is down does nothing more until it is let go, and neither
 * does the second press of a double click. A new key press, or a press elsewhere, works at once.
 * Call it when a press changes what lies under the pointer or has focus.
 */
export function endPress() {
  for (const key of held) spentKeys.add(key);
  if (press) press.at = performance.now();
  spentPress = press;
  pressIsSpent = press !== null;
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

function forgetPointer() {
  press = null;
  spentPress = null;
  pressIsSpent = false;
  refusedAt = null;
}

function onKeyDown(event: KeyboardEvent) {
  const key = keyOf(event);
  held.add(key);
  if (!event.repeat) {
    spentKeys.delete(key);
    forgetPointer();
  } else if (spentKeys.has(key)) swallow(event);
}

function onKeyUp(event: KeyboardEvent) {
  held.delete(keyOf(event));
  spentKeys.delete(keyOf(event));
}

function onPointerDown(event: PointerEvent) {
  const { clientX: x, clientY: y } = event;
  const at = performance.now();
  pressIsSpent =
    spentPress !== null &&
    at - spentPress.at <= DOUBLE_CLICK_MS &&
    Math.hypot(x - spentPress.x, y - spentPress.y) <= DOUBLE_CLICK_PX;
  press = { x, y, at };
  spentPress = pressIsSpent ? press : null;
  refusedAt = pressIsSpent ? at : null;
  // A hold starts, and a dialog's backdrop closes it, on the press itself.
  if (pressIsSpent) event.stopImmediatePropagation();
}

function onMouseDown(event: MouseEvent) {
  // A native select opens here.
  if (pressIsSpent) swallow(event);
}

function onPointerUp() {
  if (!press) return;
  press.at = performance.now();
  if (refusedAt !== null && press.at - refusedAt >= DOUBLE_CLICK_MS) spentPress = null;
}

function onClick(event: MouseEvent) {
  // A click made with the keyboard or by assistive technology has detail 0.
  if (pressIsSpent && event.detail > 0) swallow(event);
}

// One set of listeners for the page's life: a key can be down before the first dialog opens.
document.addEventListener("keydown", onKeyDown, true);
document.addEventListener("keyup", onKeyUp, true);
document.addEventListener("pointerdown", onPointerDown, true);
document.addEventListener("pointerup", onPointerUp, true);
document.addEventListener("mousedown", onMouseDown, true);
document.addEventListener("click", onClick, true);
window.addEventListener("blur", () => {
  held.clear();
  spentKeys.clear();
  forgetPointer();
});
