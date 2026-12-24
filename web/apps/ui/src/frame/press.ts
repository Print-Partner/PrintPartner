import { useLayoutEffect } from "react";

/**
 * How long after a press ends, and how near it, another press is still its double click. So is
 * one anywhere on the control it was on, or as near to that, where a phone still hands it a tap:
 * two taps of a finger can be further apart than this.
 */
const DOUBLE_CLICK_MS = 800;
const DOUBLE_CLICK_PX = 24;
/** How far from a finger a phone still looks for a button when there is none under it. */
const FINGER_PX = 48;

interface Offset {
  left: number;
  top: number;
}
/** Where an element was in the window, and how far each element around it was scrolled. */
interface Place extends Offset {
  scrolls: ReadonlyMap<Element, Offset>;
}

interface Press {
  id: number;
  x: number;
  y: number;
  /**
   * The control that it was on, if any, and the part of the window that this took up, or the text
   * that it was on. A control beside a finger counts from its click on.
   */
  on: Element | null;
  area: DOMRect | null;
  place: Place | null;
  /** The controls around it, and where each was. */
  around: ReadonlyMap<Element, Place>;
  /** The user has scrolled while it was down, so what moved with the page is where they put it. */
  scrolled: boolean;
  /** What it went down in, from the control outwards. */
  path: EventTarget[];
  isInDialog: boolean;
  /** When it went down or, after that, up. */
  at: number;
  up: boolean;
  /** Its click may still come. */
  pending: boolean;
  /** It may do nothing more. */
  refused: boolean;
  /** Another finger was down during it. A browser makes a click only of a press by one finger. */
  shared: boolean;
  /** It went down on a control that was off, which may be on when it is let go. */
  off: boolean;
  /** Until when another press here may do nothing. */
  guarded: number;
}

/** Keys that are down with what each went down in, and those that may not act until let go. */
const held = new Map<string, EventTarget[]>();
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
type Box = Pick<DOMRect, "left" | "right" | "top" | "bottom">;
/** How far `to` is from a box. Boxes that take up no room are far from everything. */
const gap = ({ left, right, top, bottom }: Box, to: Box) =>
  right > left
    ? Math.hypot(
        Math.max(left - to.right, 0, to.left - right),
        Math.max(top - to.bottom, 0, to.top - bottom),
      )
    : Infinity;
const distance = (box: Box, { x, y }: Point) => gap(box, { left: x, right: x, top: y, bottom: y });
/** Its edges count, and so does the pixel that one of them ends in. */
const isInside = (box: DOMRect, at: Point) => distance(box, at) <= 1;
/** Whether a press is where `press` was. A control beside that which has not moved is not. */
const near = (press: Press, at: Pick<Press, "x" | "y" | "on">) =>
  Math.hypot(press.x - at.x, press.y - at.y) <= DOUBLE_CLICK_PX ||
  (press.area !== null &&
    ((press.on !== null && isInside(press.area, at)) ||
      (distance(press.area, at) <= DOUBLE_CLICK_PX && !(at.on && isInPlace(press, at.on)))));

function placeOf(element: Element): Place {
  const { left, top } = element.getBoundingClientRect();
  const scrolls = new Map<Element, Offset>();
  for (let above = element.parentElement; above; above = above.parentElement) {
    if (above.scrollLeft || above.scrollTop)
      scrolls.set(above, { left: above.scrollLeft, top: above.scrollTop });
  }
  return { left, top, scrolls };
}

const isSame = (a: Offset, b: Offset) =>
  Math.abs(a.left - b.left) < 1 && Math.abs(a.top - b.top) < 1;

/**
 * Whether an element is not where it was, other than by the user's scrolling. That can be with a
 * wheel, a key, Tab or the scrollbar, and only a wheel or a finger scrolls during a press. The
 * browser scrolls by itself when a page gets too short to stay where it was, as when a list does,
 * and then other things lie under the finger.
 */
function hasMoved(element: Element, was: Place | null | undefined, { up, scrolled }: Press) {
  if (!was) return true;
  const { left, top } = element.getBoundingClientRect();
  if (isSame({ left, top }, was)) return false;
  if (!up && !scrolled) return true;
  // Where it would be now if nobody had scrolled.
  const unscrolled = { left, top };
  for (let above = element.parentElement; above; above = above.parentElement) {
    const before = was.scrolls.get(above) ?? { left: 0, top: 0 };
    const { scrollLeft, scrollTop, scrollWidth, scrollHeight, clientWidth, clientHeight } = above;
    unscrolled.left += scrollLeft - Math.min(before.left, scrollWidth - clientWidth);
    unscrolled.top += scrollTop - Math.min(before.top, scrollHeight - clientHeight);
  }
  return !isSame(unscrolled, was);
}
/** Whether an element was around `press`, and still is where it was then. */
const isInPlace = (press: Press, element: Element) =>
  !hasMoved(element, press.around.get(element), press);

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
 * closing do that by themselves. A double click whose control moved away is refused without it; a
 * control that turns into another one, or that an answer may replace late, needs it.
 *
 * The press that made the change is guarded from now on, because the change may come long after
 * it. Any other is guarded for as long as a double click of it can last, whichever input made the
 * change. Neither time starts again for a refused press, so a guard always ends by itself.
 *
 * An answer can come when the user is at something else. `changed` is what it changes, and then
 * only a press that began in there ends, also when that is gone by now.
 */
export function endPress(changed?: Element) {
  const now = performance.now();
  const isElsewhere = (path: EventTarget[]) => changed !== undefined && !path.includes(changed);
  for (const [key, path] of held) if (!isElsewhere(path)) spentKeys.add(key);
  for (const press of presses) {
    if (isElsewhere(press.path)) continue;
    // It was let go too long ago for a click to follow, as after a drag.
    if (press.up && now > press.at + DOUBLE_CLICK_MS) settle(press);
    if (press.pending) press.refused = true;
    const from = press.pending || (press === last && !keyed) ? now : press.at;
    press.guarded = Math.max(press.guarded, from + DOUBLE_CLICK_MS);
  }
}

/** Whether `endPress` ended the press that this pointer makes, as for a drag that ends now. */
export const isPressEnded = (id: number) => pressOf(id)?.refused ?? false;

/**
 * Forgets the page's clicks before a shortcut that opens a dialog, so a click in it works at once.
 * Only the shortcut may say so: at any other key, a click's late answer can be what makes the
 * change. A click on a control in a dialog stays, because its answer may still close that dialog.
 */
export function forgetClicks() {
  const now = performance.now();
  presses = presses.filter((press) => press.pending || press.isInDialog || now <= press.guarded);
}

/** Keeps the press that opens or closes a dialog on its own side of it. */
export function useDialogPress() {
  useLayoutEffect(() => {
    endPress();
    return () => endPress();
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
  if (!event.repeat || !held.has(key)) held.set(key, event.composedPath());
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

/**
 * Put on a control that stops something on its way, such as a print. Wherever it appears, a press
 * on it works at once: one that nobody meant only stops, and one that is ignored lets it go on. So
 * it works too while another finger is down, as on the button that was held to start the print.
 */
export const STOPS = { "data-stops": "" };
const isStop = (target: EventTarget | null | undefined): target is HTMLElement =>
  target instanceof HTMLElement && target.matches("[data-stops]");

/**
 * Whether the click of a finger comes to another control than it went down on, which took that
 * one's place in between, as when a list is read again. A mouse makes no such click. A label hands
 * its click to its own field, which is neither a button nor a link. A phone hands a finger that
 * went down just beside a button to that button, which must then be where it was.
 */
function isRetargeted(press: Press, clicked: Element | null) {
  if (!clicked || clicked === press.on || !clicked.matches("button, a")) return false;
  return press.on !== null || !isInPlace(press, clicked);
}

/** The controls that a finger at `at`, or a double click of what is in `area`, can reach. */
function placesAround(at: Point, area: Box | null): ReadonlyMap<Element, Place> {
  const isAround = (box: Box) =>
    distance(box, at) <= FINGER_PX || (area !== null && gap(box, area) <= DOUBLE_CLICK_PX);
  return new Map(
    [...document.querySelectorAll(CONTROL)]
      .filter((control) => isAround(control.getBoundingClientRect()))
      .map((control) => [control, placeOf(control)]),
  );
}

/** The element if it holds text itself, as a file's name does and the page around it does not. */
const textAt = (target: EventTarget | null) =>
  target instanceof Element &&
  [...target.childNodes].some((node) => node instanceof Text && node.data.trim() !== "")
    ? target
    : null;

/** The control of a press, with what is known of it. */
function pressed(on: Element | null, event: Event) {
  return {
    on,
    area: (on ?? textAt(event.target))?.getBoundingClientRect() ?? null,
    place: on && placeOf(on),
    path: event.composedPath(),
    isInDialog: on?.closest("[role=dialog], [role=alertdialog]") != null,
  };
}

/**
 * Whether something else lies where the control of `press` was, as when an answer shows a link or
 * a list is read again. Outside a dialog a link opens another page, which is there to be pressed.
 * A press on no control, as on a file's name, has a double click too: a control that came there
 * since then is not what it was meant for.
 */
function movedAway(press: Press, now: number, at: Pick<Press, "x" | "y" | "on">) {
  const { on, area } = press;
  if (on === at.on || now > press.at + DOUBLE_CLICK_MS) return false;
  if (!on) return at.on !== null && !isInPlace(press, at.on);
  if (!press.isInDialog && on.matches("a")) return false;
  if (!on.isConnected) return true;
  if (!hasMoved(on, press.place, press)) return false;
  return (
    !isInside(on.getBoundingClientRect(), press) ||
    (area !== null && distance(area, at) <= DOUBLE_CLICK_PX && !(at.on && isInPlace(press, at.on)))
  );
}

function onPointerDown(event: PointerEvent) {
  // The other buttons press no control, and no click follows them.
  if (event.button > 0) return;
  const { clientX: x, clientY: y, pointerId: id } = event;
  const now = performance.now();
  const on = controlAt(event.target);
  const at = { x, y, on };
  const refused =
    !event.composedPath().some(isStop) &&
    presses.some((press) => near(press, at) && (now <= press.guarded || movedAway(press, now, at)));
  const what = pressed(on, event);
  const around = placesAround(at, what.area);
  const off = isOff(event.target);
  // One that the browser took over ended without going up, and only its guard is left.
  const others = presses.filter((press) => press.pending && !press.up);
  for (const press of others) press.shared = true;
  const shared = others.length > 0;
  const starts = { shared, at: now, up: false, pending: true, scrolled: false, guarded: 0 };
  last = { id, x, y, ...what, around, refused, off, ...starts };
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

function onPointerUp({ pointerId, clientX: x, clientY: y }: PointerEvent) {
  const press = pressOf(pointerId);
  if (!press) return;
  // What it was on went away under it, as when a list is read again. It does nothing, and
  // neither may its double click, which would be on what lies there now.
  const isGone = press.on && (!press.on.isConnected || hasMoved(press.on, press.place, press));
  press.around = new Map([...press.around].filter(([control]) => isInPlace(press, control)));
  press.up = true;
  press.at = performance.now();
  if (press.guarded || isGone) press.guarded = press.at + DOUBLE_CLICK_MS;
  last = press;
  keyed = false;
  // No click is to come. If one does, it finds nothing left to stop. A finger that slid off, as from
  // beside a dialog onto it, takes its press back.
  const stop = press.shared ? press.path.find(isStop) : undefined;
  if (stop?.contains(document.elementFromPoint(x, y))) stop.click();
}

/**
 * The user scrolls, with a wheel or a finger. What comes under it then is what they looked for, so
 * a tap on no control has no double click any more.
 */
function onScrolling() {
  const now = performance.now();
  presses = presses.filter((press) => press.on || press.pending || now <= press.guarded);
  for (const press of presses) press.scrolled = true;
}

function onPointerCancel({ pointerId }: PointerEvent) {
  // The browser took it over, most often to scroll.
  onScrolling();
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
  const clicked = controlAt(event.target);
  if (press && (press.refused || (press.off && !isOff(event.target)))) swallow(event);
  else if (press && isRetargeted(press, clicked)) swallow(event);
  else if (press && clicked && !press.on) {
    const what = pressed(clicked, event);
    const around = new Map([...placesAround(press, what.area), ...press.around]);
    Object.assign(press, what, { around });
  }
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
document.addEventListener("wheel", onScrolling, { capture: true, passive: true });
window.addEventListener("blur", () => {
  // The window may never see these end. A key it misses needs nothing: only its repeats are
  // refused, and a new press of it comes before those.
  for (const press of presses) press.up = true;
});
