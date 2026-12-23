import { useLayoutEffect } from "react";

/**
 * How long after a press ends, or what lies under it changes, and how near it, another press is
 * still its double click. A refused press does not start that time again.
 */
const DOUBLE_CLICK_MS = 800;
const DOUBLE_CLICK_PX = 24;

interface Press {
  x: number;
  y: number;
  /** When it ended, or last changed what lies under it. */
  at: number;
  /** It may do nothing more, whatever else is pressed before its click. */
  refused: boolean;
  up: boolean;
}

/** Keys that are down, and those of them that may not act again until they are let go. */
const held = new Set<string>();
const spentKeys = new Set<string>();
/** Presses whose click may still come, by pointer. */
const presses = new Map<number, Press>();
/** The press that went down or up last. Its mouse events come next, and they do not name it. */
let last: Press | null = null;
/** A key went down since then: while one is down, it is the key that makes a change. */
let keyed = false;
/** The presses that may have made the last change. A double click of any of them may not act. */
let spent: Press[] = [];

const isRecent = ({ at }: Press) => performance.now() - at <= DOUBLE_CLICK_MS;

/** Its click has come, or never will, so there is nothing left to refuse. */
function forget(id: number, press: Press) {
  presses.delete(id);
  press.refused = false;
}

/**
 * Ends the current press: a key that is down does nothing more until it is let go, and neither
 * does the second press of a double click. A new key press, or a press elsewhere, works at once,
 * and neither lifts the refusal early: it always ends by itself.
 * Call it when a press changes what lies under the pointer or has focus.
 */
export function endPress() {
  for (const key of held) spentKeys.add(key);
  const causes = new Set(presses.values());
  for (const press of causes) press.refused = true;
  if (last && !(keyed && held.size > 0)) causes.add(last);
  for (const press of causes) press.at = performance.now();
  spent = [...spent.filter((press) => !causes.has(press) && isRecent(press)), ...causes];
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

function onKeyDown(event: KeyboardEvent) {
  const key = keyOf(event);
  held.add(key);
  if (!event.repeat) {
    spentKeys.delete(key);
    keyed = true;
  } else if (spentKeys.has(key)) swallow(event);
}

function onKeyUp(event: KeyboardEvent) {
  held.delete(keyOf(event));
  spentKeys.delete(keyOf(event));
}

function onPointerDown(event: PointerEvent) {
  const { clientX: x, clientY: y, pointerId } = event;
  const refused = spent.some(
    (press) => isRecent(press) && Math.hypot(x - press.x, y - press.y) <= DOUBLE_CLICK_PX,
  );
  // A press that ended without a click, such as a drag, gets none after this.
  for (const [id, press] of presses) if (press.up) forget(id, press);
  last = { x, y, at: performance.now(), refused, up: false };
  keyed = false;
  presses.set(pointerId, last);
  // A hold starts, and a dialog's backdrop closes it, on the press itself.
  if (refused) event.stopImmediatePropagation();
}

function onPointerUp({ pointerId }: PointerEvent) {
  const press = presses.get(pointerId);
  if (!press) return;
  press.up = true;
  press.at = performance.now();
  last = press;
  keyed = false;
}

function onPointerCancel({ pointerId }: PointerEvent) {
  const press = presses.get(pointerId);
  if (press) forget(pointerId, press);
}

function onMouseDown(event: MouseEvent) {
  // A native select opens here.
  if (last?.refused) swallow(event);
}

function onClick(event: MouseEvent) {
  // A click made with the keyboard or by assistive technology has detail 0.
  if (event.detail === 0) return;
  // Not every browser says which press a click belongs to.
  const { pointerId } = event as Partial<PointerEvent>;
  const press = pointerId === undefined ? last : presses.get(pointerId);
  if (press?.refused) swallow(event);
  for (const [id, press] of presses) if (press.up) forget(id, press);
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
  held.clear();
  spentKeys.clear();
  // The window may never see these end.
  for (const press of presses.values()) press.up = true;
});
