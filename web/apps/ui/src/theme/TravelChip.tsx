import { useEffect, useState } from "react";
import "./travel-chip.css";
import { useReducedMotion } from "./useReducedMotion";

/** `travel` moves something on to its next place; `requeue` sends it back to wait. */
export type TravelKind = "travel" | "requeue";

export interface TravelChipProps {
  /** Short visible name of the thing that moved, such as "Left arm". */
  label: string;
  /** Full sentence for assistive technology, such as "Requeued Left arm to Plate 3". */
  message: string;
  kind?: TravelKind;
}

/**
 * A chip that shows where a thing just went. With full motion it slides in over
 * `--motion-duration-slow` (200ms at most) from the side it came from. With
 * reduced motion every duration token is 0ms, so it appears at once with a
 * highlighted edge instead.
 *
 * `message` goes to a polite live region once per change: the region mounts
 * empty, because screen readers ignore what a live region holds at mount, and is
 * filled on the next tick. A re-render with the same `message` says nothing new.
 * A new `message` remounts the chip so the movement plays again.
 */
export function TravelChip({ label, message, kind = "travel" }: TravelChipProps) {
  const reduced = useReducedMotion();
  const [announced, setAnnounced] = useState("");
  useEffect(() => {
    const timer = setTimeout(() => setAnnounced(message), 0);
    return () => clearTimeout(timer);
  }, [message]);
  return (
    <span className="pp-travel-chip-cue">
      <span
        key={message}
        className="pp-travel-chip"
        data-kind={kind}
        data-motion={reduced ? "reduced" : "full"}
      >
        {label}
      </span>
      <span role="status" aria-live="polite" className="pp-visually-hidden">
        {announced}
      </span>
    </span>
  );
}
