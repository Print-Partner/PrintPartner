import { useLayoutEffect } from "react";

/** How long after a press ends, and how near it, another press is still its double click. */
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
let clickIsSpent = false;

/**
 * Ends the current press: a key that is down does nothing more until it is let go, and neither
 * does the second click of a double click. A new key press, or a press elsewhere, works at once.
 * Call it when a press changes what lies under the pointer or has focus.
 */
export function endPress() {
  for (const key of held) spentKeys.add(key);
  spentPress = press;
  clickIsSpent = press !== null;
}

/** Keeps the press that opens or closes a dialog on its own side of it. */
export function useDialogPress() {
  useLayoutEffect(() => {
    endPress();
    return endPress;
  }, []);
}

const keyOf = (event: KeyboardEvent) => event.code || event.key.toLowerCase();

function swallow(event: Event) {
  event.preventDefault();
  event.stopPropagation();
}

function forgetPointer() {
  press = null;
  spentPress = null;
  clickIsSpent = false;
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

function onPointerDown({ clientX: x, clientY: y }: PointerEvent) {
  const at = performance.now();
  clickIsSpent =
    spentPress !== null &&
    at - spentPress.at <= DOUBLE_CLICK_MS &&
    Math.hypot(x - spentPress.x, y - spentPress.y) <= DOUBLE_CLICK_PX;
  press = { x, y, at };
  spentPress = clickIsSpent ? press : null;
}

function onPointerUp() {
  if (press) press.at = performance.now();
}

function onClick(event: MouseEvent) {
  // A click made with the keyboard or by assistive technology has detail 0.
  if (clickIsSpent && event.detail > 0) swallow(event);
}

// One set of listeners for the page's life: a key can be down before the first dialog opens.
document.addEventListener("keydown", onKeyDown, true);
document.addEventListener("keyup", onKeyUp, true);
document.addEventListener("pointerdown", onPointerDown, true);
document.addEventListener("pointerup", onPointerUp, true);
document.addEventListener("click", onClick, true);
window.addEventListener("blur", () => {
  held.clear();
  spentKeys.clear();
  forgetPointer();
});
