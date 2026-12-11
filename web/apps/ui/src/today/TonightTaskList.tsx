import {
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
  useState,
  useSyncExternalStore,
  type KeyboardEvent,
  type ReactNode,
} from "react";
import { Link } from "react-router";
import type { TonightItem } from "./tonightSort";
import "./tonight-sort.css";

/** How long a tile that resolved or changed tier keeps its slot before the list re-sorts. */
export const HOLD_MS = 200;
/** How long rows slide to their new place; matches --motion-duration-slow. */
export const MOVE_MS = 200;
/** The longest a re-sort may take from the change to settled rows. */
export const RESORT_BUDGET_MS = 1000;

const REDUCED_MOTION = "(prefers-reduced-motion: reduce)";
const reducedQuery = () =>
  typeof window.matchMedia === "function" ? window.matchMedia(REDUCED_MOTION) : null;
const subscribe = (onChange: () => void) => {
  const query = reducedQuery();
  query?.addEventListener("change", onChange);
  return () => query?.removeEventListener("change", onChange);
};
const useReducedMotion = () =>
  useSyncExternalStore(
    subscribe,
    () => reducedQuery()?.matches ?? false,
    () => false,
  );

type Phase = "settled" | "holding" | "moving";

/** Puts a row back where it was by `dy` pixels, then lets the stylesheet slide it home. */
function slideFrom(el: HTMLElement, dy: number) {
  el.style.transition = "none";
  el.style.transform = `translateY(${dy}px)`;
  void el.offsetHeight;
  requestAnimationFrame(() => {
    el.style.transition = "";
    el.style.transform = "";
  });
}

const sameItems = (a: readonly TonightItem[], b: readonly TonightItem[]) =>
  JSON.stringify(a) === JSON.stringify(b);

/**
 * Tonight's printers, most severe first. When a tile resolves or changes tier, its slot
 * keeps its height for HOLD_MS so the control under the pointer or focus does not jump,
 * then the rows slide to the new order. With reduced motion the new order shows at once.
 */
export function TonightTaskList({
  items,
  controls,
  action,
  onRowKey,
}: {
  items: readonly TonightItem[];
  /** Extra controls for a row, such as Cancel print on a running printer. */
  controls?: (item: TonightItem) => ReactNode;
  /** A control that takes the place of the row's next-step link, such as Re-queue. */
  action?: (item: TonightItem) => ReactNode;
  /** Keys pressed while focus is inside a row. */
  onRowKey?: (item: TonightItem, event: KeyboardEvent<HTMLLIElement>) => void;
}) {
  const reduced = useReducedMotion();
  const [shown, setShown] = useState(items);
  const [phase, setPhase] = useState<Phase>("settled");
  // Tiles held in their slot, with the height each had when it resolved.
  const [held, setHeld] = useState<ReadonlyMap<string, number>>(new Map());
  const [open, setOpen] = useState<ReadonlySet<string>>(new Set());
  const rows = useRef(new Map<string, HTMLLIElement>());
  const shownRef = useRef(shown);
  shownRef.current = shown;
  // Row tops before a re-sort, for the slide.
  const before = useRef<Map<string, number> | null>(null);
  // The control that had focus before a re-sort. Moving a row can drop focus, so it returns.
  const focused = useRef<HTMLElement | null>(null);

  useEffect(() => {
    const prev = shownRef.current;
    // Back to what is shown, say a change reverted within the hold: end any hold it started.
    if (sameItems(items, prev)) {
      setHeld((was) => (was.size === 0 ? was : new Map()));
      setPhase((was) => (was === "holding" ? "settled" : was));
      return;
    }
    const keepFocus = () => {
      const active = document.activeElement;
      focused.current =
        active instanceof HTMLElement && [...rows.current.values()].some((r) => r.contains(active))
          ? active
          : null;
    };
    if (reduced) {
      keepFocus();
      setHeld(new Map());
      setShown(items);
      setPhase("settled");
      return;
    }
    const commit = () => {
      before.current = new Map(
        [...rows.current].map(([id, el]) => [id, el.getBoundingClientRect().top]),
      );
      keepFocus();
      setHeld(new Map());
      setShown(items);
      setPhase("moving");
    };
    const next = new Map(items.map((i) => [i.id, i.severity]));
    const changed = prev.filter((i) => next.get(i.id) !== i.severity);
    if (changed.length === 0) {
      commit();
      return;
    }
    setHeld(
      new Map(
        changed.map((i) => [i.id, rows.current.get(i.id)?.getBoundingClientRect().height ?? 0]),
      ),
    );
    setPhase("holding");
    const timer = setTimeout(commit, HOLD_MS);
    return () => clearTimeout(timer);
  }, [items, reduced]);

  useLayoutEffect(() => {
    const keep = focused.current;
    focused.current = null;
    if (keep?.isConnected && document.activeElement !== keep) keep.focus({ preventScroll: true });
    const tops = before.current;
    before.current = null;
    if (!tops) return;
    for (const [id, el] of rows.current) {
      const top = tops.get(id);
      const dy = top === undefined ? 0 : top - el.getBoundingClientRect().top;
      if (dy !== 0) slideFrom(el, dy);
    }
    const timer = setTimeout(() => setPhase("settled"), MOVE_MS);
    return () => clearTimeout(timer);
  }, [shown]);

  const toggle = (id: string) =>
    setOpen((was) => {
      const now = new Set(was);
      if (!now.delete(id)) now.add(id);
      return now;
    });

  if (shown.length === 0) return <p className="pp-muted">No printer needs you tonight.</p>;
  return (
    <ol
      className="pp-tonight"
      aria-label="Tonight's printers"
      data-sort-state={phase}
      data-motion={reduced ? "reduced" : "full"}
    >
      {shown.map((item) => (
        <TonightRow
          key={item.id}
          item={item}
          heldHeight={held.get(item.id)}
          open={open.has(item.id)}
          controls={controls?.(item)}
          action={action?.(item)}
          onKey={onRowKey && ((event) => onRowKey(item, event))}
          onToggle={() => toggle(item.id)}
          rowRef={(el) => {
            if (el) rows.current.set(item.id, el);
            else rows.current.delete(item.id);
          }}
        />
      ))}
    </ol>
  );
}

function TonightRow({
  item,
  heldHeight,
  open,
  controls,
  action,
  onKey,
  onToggle,
  rowRef,
}: {
  action: ReactNode;
  onKey?: (event: KeyboardEvent<HTMLLIElement>) => void;
  item: TonightItem;
  heldHeight: number | undefined;
  open: boolean;
  controls: ReactNode;
  onToggle: () => void;
  rowRef: (el: HTMLLIElement | null) => void;
}) {
  const panelId = useId();
  const holding = heldHeight !== undefined;
  return (
    <li
      ref={rowRef}
      className="pp-tonight-row"
      data-severity={item.severity}
      data-phase={holding ? "resolving" : undefined}
      style={holding ? { minHeight: `${heldHeight}px` } : undefined}
      onKeyDown={onKey}
    >
      <div className="pp-tonight-head">
        <span className="pp-tonight-status" data-severity={item.severity}>
          <span aria-hidden="true" className="pp-tonight-mark" />
          {item.status}
        </span>
        <span className="pp-tonight-name">{item.printer}</span>
        {action ?? (
          <Link
            to={item.action.to}
            className="pp-link pp-tonight-action"
            aria-label={`${item.action.label} ${item.printer}`}
          >
            {item.action.label}
          </Link>
        )}
        <button
          type="button"
          className="pp-button pp-tonight-why"
          aria-expanded={open}
          aria-controls={panelId}
          aria-label={`Why ${item.printer} is ${item.status.toLowerCase()}`}
          onClick={onToggle}
        >
          Why
        </button>
      </div>
      {controls}
      <p id={panelId} className="pp-tonight-reason" hidden={!open}>
        {item.why}
      </p>
    </li>
  );
}
