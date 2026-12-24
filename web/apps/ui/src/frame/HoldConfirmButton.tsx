import {
  useCallback,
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
 * releasing early, leaving the button, losing focus or going offline cancels. So does a
 * second finger anywhere else, which may be on its way to Cancel; one on the button itself
 * is ignored. The keyboard equivalent is Enter or Space, and assistive technology activates it the same way: those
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
  const button = useRef<HTMLButtonElement>(null);
  const timer = useRef<number | null>(null);
  /** The pointer holding the button, while a hold runs. */
  const holder = useRef<number | null>(null);
  // The click that ends a pointer press must not confirm again (or confirm an early release).
  const pressed = useRef(false);
  const [holding, setHolding] = useState(false);

  const stop = useCallback(() => {
    if (timer.current !== null) window.clearTimeout(timer.current);
    timer.current = null;
    holder.current = null;
    setHolding(false);
  }, []);
  /** Ends a hold that no click will follow, so the next Enter or Space still confirms. */
  const abandon = useCallback(() => {
    stop();
    pressed.current = false;
  }, [stop]);

  // Going offline mid-hold cancels it, and unmounting mid-hold confirms nothing.
  useEffect(() => {
    if (offline) abandon();
  }, [offline, abandon]);
  useEffect(() => {
    if (!holding) return;
    const onOther = ({ target }: Event) => {
      if (!button.current?.contains(target as Node)) abandon();
    };
    // On the window, so that it also sees a press that `press.ts` refuses as a double tap.
    window.addEventListener("pointerdown", onOther, true);
    return () => window.removeEventListener("pointerdown", onOther, true);
  }, [holding, abandon]);
  useEffect(() => {
    const pending = timer;
    return () => {
      if (pending.current !== null) window.clearTimeout(pending.current);
    };
  }, []);

  const onPointerDown = (event: PointerEvent<HTMLButtonElement>) => {
    if (offline || event.button !== 0 || timer.current !== null) return;
    holder.current = event.pointerId;
    // A browser gives a finger's events to what it touched first, and then never says that it left.
    // jsdom has no pointer capture.
    const touched = event.target as Element;
    if (touched.hasPointerCapture?.(event.pointerId))
      touched.releasePointerCapture(event.pointerId);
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
        ref={button}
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
