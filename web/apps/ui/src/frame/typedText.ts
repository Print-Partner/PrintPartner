/** Boxes that hold the user's words. A search or a password is not worth keeping a page for. */
const TEXT =
  "textarea, input:is([type=text], [type=email], [type=url], [type=number], [type=date], :not([type])):not([role=combobox])";

/**
 * Whether the user typed on this page since they came to it. Whether that text is saved by now is
 * not known here: only its own form can tell, and a wrong guess would lose it.
 */
let typed = false;

document.addEventListener(
  "input",
  ({ target }) => {
    if (target instanceof Element && target.matches(TEXT)) typed = true;
  },
  true,
);

export const typedHere = () => typed;

/** The user is on another page now. */
export const forgetTyped = () => {
  typed = false;
};
