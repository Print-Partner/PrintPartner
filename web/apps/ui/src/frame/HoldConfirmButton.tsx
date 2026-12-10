import {
  useEffect,
  useId,
  useRef,
  useState,
  type MouseEvent,
  type PointerEvent,
  type ReactNode,
} from "react";
import { OFFLINE_REASON, useConnection } from "./connection";

/** How long a pointer must stay pressed to confirm. */
const HOLD_MS = 800;

/**
 * Confirms a consequential action, such as starting a print. A pointer (touch, pen or
 * mouse) must press and hold it for HOLD_MS, so a stray tap on a phone starts nothing;
 * releasing early, leaving the button, losing focus or going offline cancels. Only the
 * pointer that started a hold can end it; a second finger is ignored. The keyboard
 * equivalent is Enter or Space, and assistive technology activates it the same way: those
 * clicks carry no pointer, so they confirm at once. Offline it stays focusable,
 * aria-disabled, with the reason, like MutationButton.
 */
export function HoldConfirmButton({
  children,
  onConfirm,
}: {
  children: ReactNode;
  onConfirm: () => void;
}) {
  const offline = useConnection() === "offline";
  const hintId = useId();
  const reasonId = useId();
  const timer = useRef<number | null>(null);
  /** The pointer holding the button, while a hold runs. */
  const holder = useRef<number | null>(null);
  // The click that ends a pointer press must not confirm again (or confirm an early release).
  const pressed = useRef(false);
  const [holding, setHolding] = useState(false);

  const stop = () => {
    if (timer.current !== null) window.clearTimeout(timer.current);
    timer.current = null;
    holder.current = null;
    setHolding(false);
  };
  /** Ends a hold that no click will follow, so the next Enter or Space still confirms. */
  const abandon = () => {
    stop();
    pressed.current = false;
  };

  // Going offline mid-hold cancels it, and unmounting mid-hold confirms nothing.
  useEffect(() => {
    if (!offline) return;
    if (timer.current !== null) window.clearTimeout(timer.current);
    timer.current = null;
    holder.current = null;
    pressed.current = false;
    setHolding(false);
  }, [offline]);
  useEffect(() => {
    const pending = timer;
    return () => {
      if (pending.current !== null) window.clearTimeout(pending.current);
    };
  }, []);

  const onPointerDown = (event: PointerEvent<HTMLButtonElement>) => {
    if (offline || event.button !== 0 || timer.current !== null) return;
    holder.current = event.pointerId;
    // jsdom and some webviews have no pointer capture; the hold works without it.
    try {
      event.currentTarget.setPointerCapture?.(event.pointerId);
    } catch {
      // A pointer that is no longer active cannot be captured.
    }
    pressed.current = true;
    setHolding(true);
    timer.current = window.setTimeout(() => {
      timer.current = null;
      holder.current = null;
      setHolding(false);
      onConfirm();
    }, HOLD_MS);
  };
  const ownPointer = (event: PointerEvent) =>
    holder.current === null || event.pointerId === holder.current;
  const onClick = (event: MouseEvent) => {
    if (pressed.current) {
      pressed.current = false;
      return;
    }
    // detail 0: Enter, Space or an assistive technology, not a pointer press.
    if (!offline && event.detail === 0) onConfirm();
  };

  return (
    <span className="pp-mutation">
      <button
        type="button"
        className="pp-button pp-button-primary pp-hold-confirm"
        data-holding={holding || undefined}
        style={{ ["--hold-ms" as string]: `${HOLD_MS}ms` }}
        aria-disabled={offline || undefined}
        aria-describedby={offline ? reasonId : hintId}
        onPointerDown={onPointerDown}
        // A release ends the hold; the click that follows it is swallowed.
        onPointerUp={(event) => ownPointer(event) && stop()}
        onPointerLeave={(event) => ownPointer(event) && abandon()}
        onPointerCancel={(event) => ownPointer(event) && abandon()}
        onBlur={abandon}
        onContextMenu={(event) => event.preventDefault()}
        onClick={onClick}
      >
        {children}
      </button>
      {offline ? (
        <span id={reasonId} className="pp-mutation-reason">
          {OFFLINE_REASON}
        </span>
      ) : (
        <span id={hintId} className="pp-hold-hint">
          Press and hold, or press Enter.
        </span>
      )}
    </span>
  );
}
