import { fireEvent } from "@testing-library/react";

/** The user has typed on this page, so it stays open when its session ends. */
export function typeOnPage() {
  const box = document.body.appendChild(document.createElement("textarea"));
  fireEvent.input(box, { target: { value: "note" } });
  box.remove();
}
