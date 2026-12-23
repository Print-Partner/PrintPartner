import * as RadixDialog from "@radix-ui/react-dialog";
import { useState, type ReactNode } from "react";

/**
 * Ignores a key the user is still holding from inside a closed dialog, until it is let go or
 * another is pressed. Its repeats would otherwise press the control that gets focus back.
 */
function ignoreHeldKey() {
  const stop = () => {
    document.removeEventListener("keydown", onKeyDown, true);
    document.removeEventListener("keyup", stop, true);
  };
  const onKeyDown = (event: KeyboardEvent) => {
    if (!event.repeat) return stop();
    event.preventDefault();
    event.stopPropagation();
  };
  document.addEventListener("keydown", onKeyDown, true);
  document.addEventListener("keyup", stop, true);
}

/**
 * A modal dialog on Radix Dialog (docs/architecture.md): it traps focus, hides the page
 * behind it from assistive technology, closes on Escape or a backdrop click and returns
 * focus to the element that opened it. The content sits inside the overlay so a tall
 * dialog scrolls at 400% zoom.
 */
export function Dialog({
  title,
  onClose,
  children,
  className = "",
}: {
  title: string;
  onClose: () => void;
  children: ReactNode;
  className?: string;
}) {
  // Radix returns focus to a Dialog.Trigger; these dialogs open from shortcuts too, so
  // remember whatever had focus when this one opened.
  const [opener] = useState(() => document.activeElement as HTMLElement | null);
  return (
    <RadixDialog.Root open onOpenChange={(open) => !open && onClose()}>
      <RadixDialog.Portal>
        <RadixDialog.Overlay className="pp-backdrop">
          <RadixDialog.Content
            className={`pp-dialog ${className}`}
            aria-describedby={undefined}
            // Escape during IME composition cancels the composition, not the dialog.
            onEscapeKeyDown={(event) => event.isComposing && event.preventDefault()}
            onCloseAutoFocus={(event) => {
              event.preventDefault();
              ignoreHeldKey();
              opener?.focus();
            }}
          >
            <RadixDialog.Title className="pp-dialog-title">{title}</RadixDialog.Title>
            {children}
          </RadixDialog.Content>
        </RadixDialog.Overlay>
      </RadixDialog.Portal>
    </RadixDialog.Root>
  );
}
