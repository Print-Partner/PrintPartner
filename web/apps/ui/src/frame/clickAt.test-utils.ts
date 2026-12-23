import { fireEvent } from "@testing-library/react";

let place = 0;
/** A `clientX` no other test has clicked at, as its click may be too recent for one there now. */
export const newPlace = () => (place += 100);

/**
 * One click with the mouse. All are at one place unless `clientX` says otherwise, so two in a row
 * are a double click. Returns false when it was stopped (`press.ts`).
 */
export function clickAt(el: Element, clientX = 100, beforeRelease = () => {}) {
  const at = { clientX, clientY: 300, button: 0 };
  fireEvent.pointerDown(el, at);
  beforeRelease();
  fireEvent.pointerUp(el, at);
  return fireEvent.click(el, { ...at, detail: 1 });
}
