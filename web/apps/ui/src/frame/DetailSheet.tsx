import { useRef, useState, type PointerEvent, type ReactNode } from "react";
import { useConnection } from "./connection";
import { isPressEnded, STOPS } from "./press";
import * as RadixDialog from "./radixDialog";
import "./sheet.css";

/** How far, in CSS pixels, a downward drag on the handle must travel to close the sheet. */
const SWIPE_CLOSE_PX = 80;

/**
 * Details and short tasks beside the screen they came from, on Radix Dialog: a side
 * panel on a wide window and a bottom sheet below phone width (sheet.css). It traps
 * focus, hides the page from assistive technology, and closes on Escape, the backdrop,
 * the Close button or a downward swipe on its handle, then returns focus to whatever
 * opened it. While Print Partner is offline it says so, and the actions inside stay
 * gated by their own buttons (MutationButton, HoldConfirmButton). `stops` is for when closing it
 * stops something on its way (`STOPS`).
 */
export function DetailSheet({
  title,
  onClose,
  stops = false,
  children,
}: {
  title: string;
  onClose: () => void;
  stops?: boolean;
  children: ReactNode;
}) {
  // Radix returns focus to a Dialog.Trigger; sheets open from rows and buttons that are
  // not triggers, so remember whatever had focus when this one opened.
  const [opener] = useState(() => document.activeElement as HTMLElement | null);
  const offline = useConnection() === "offline";
  const dragFrom = useRef<number | null>(null);
  const [drag, setDrag] = useState(0);

  const onPointerDown = (event: PointerEvent<HTMLDivElement>) => {
    dragFrom.current = event.clientY;
    event.currentTarget.setPointerCapture?.(event.pointerId);
  };
  const onPointerMove = (event: PointerEvent<HTMLDivElement>) => {
    if (dragFrom.current !== null) setDrag(Math.max(0, event.clientY - dragFrom.current));
  };
  const endDrag = (event: PointerEvent<HTMLDivElement>) => {
    if (dragFrom.current === null) return;
    const moved = event.clientY - dragFrom.current;
    dragFrom.current = null;
    setDrag(0);
    if (moved >= SWIPE_CLOSE_PX && !isPressEnded(event.pointerId)) onClose();
  };

  return (
    <RadixDialog.Root open onOpenChange={(open) => !open && onClose()}>
      <RadixDialog.Portal>
        <RadixDialog.Overlay className="pp-sheet-backdrop" {...(stops && STOPS)} />
        <RadixDialog.Content
          className="pp-sheet"
          aria-describedby={undefined}
          style={drag > 0 ? { transform: `translateY(${drag}px)` } : undefined}
          // Escape during IME composition cancels the composition, not the sheet.
          onEscapeKeyDown={(event) => event.isComposing && event.preventDefault()}
          onCloseAutoFocus={(event) => {
            event.preventDefault();
            opener?.focus();
          }}
        >
          <div
            className="pp-sheet-handle"
            data-testid="sheet-handle"
            aria-hidden="true"
            onPointerDown={onPointerDown}
            onPointerMove={onPointerMove}
            onPointerUp={endDrag}
            onPointerCancel={() => {
              dragFrom.current = null;
              setDrag(0);
            }}
          />
          <div className="pp-sheet-header">
            <RadixDialog.Title className="pp-sheet-title">{title}</RadixDialog.Title>
            <RadixDialog.Close className="pp-button" {...(stops && STOPS)}>
              Close
            </RadixDialog.Close>
          </div>
          {offline && (
            <p role="note" className="pp-banner" data-kind="stale">
              Offline. These are the last-known details; actions wait until Print Partner
              reconnects.
            </p>
          )}
          <div className="pp-sheet-body">{children}</div>
        </RadixDialog.Content>
      </RadixDialog.Portal>
    </RadixDialog.Root>
  );
}
