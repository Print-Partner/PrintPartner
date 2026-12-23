/** Boxes that hold the user's words. A search or a password is not worth keeping a page for. */
const TEXT =
  "textarea, input:is([type=text], [type=email], [type=url], [type=number], [type=date], :not([type])):not([role=combobox])";
/**
 * Marks where the user typed: the dialog or form, which goes away once it is saved or closed and
 * may swap its boxes before that, or else the box itself. A mark goes with its element, so no
 * text is kept here.
 */
const TYPED = "data-typed";

const isText = (target: EventTarget | null): target is HTMLInputElement | HTMLTextAreaElement =>
  target instanceof Element && target.matches(TEXT);

document.addEventListener(
  "input",
  ({ target }) => {
    if (!isText(target)) return;
    const holder = target.closest("[role=dialog]") ?? target.closest("form") ?? target;
    holder.setAttribute(TYPED, "");
  },
  true,
);

// A box outside a form, as in the Plan, saves when the user leaves it.
document.addEventListener(
  "focusout",
  ({ target }) => {
    if (isText(target)) target.removeAttribute(TYPED);
  },
  true,
);

/** Whether the page shows typed text that closing it would lose. */
export function hasTypedText() {
  const boxes = document.querySelectorAll<HTMLInputElement | HTMLTextAreaElement>(TEXT);
  return [...boxes].some(
    (box) =>
      box.value.trim() !== "" &&
      (box.closest(`[${TYPED}]`) !== null || box.getAttribute("aria-invalid") === "true"),
  );
}
