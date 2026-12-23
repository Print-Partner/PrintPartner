/** Text boxes typed in on this page whose text no change is known to have saved. */
const typed = new Set<HTMLInputElement | HTMLTextAreaElement>();

/** Boxes that hold the user's words. A search or a password is not worth keeping a page for. */
const TEXT =
  "textarea, input:is([type=text], [type=email], [type=url], [type=number], [type=date], :not([type])):not([role=combobox])";

document.addEventListener(
  "input",
  ({ target }) => {
    if (!(target instanceof Element && target.matches(TEXT))) return;
    typed.add(target as HTMLInputElement | HTMLTextAreaElement);
    for (const box of typed) if (!box.isConnected) typed.delete(box);
  },
  true,
);

/** Whether the page still shows typed text that closing it would lose. */
export const hasTypedText = () =>
  [...typed].some((box) => box.isConnected && box.value.trim() !== "");

const holds = (sent: unknown, text: string): boolean =>
  typeof sent === "object" && sent !== null
    ? Object.values(sent).some((part) => holds(part, text))
    : String(sent).trim() === text;

/** A change that sent `sent` was saved, and with it each box whose text it held. */
export function typedTextSaved(sent: unknown) {
  for (const box of typed) if (holds(sent, box.value.trim())) typed.delete(box);
}
