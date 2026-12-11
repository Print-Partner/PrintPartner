import {
  Fragment,
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type FocusEvent,
  type ReactNode,
} from "react";
import "./vlist.css";

/** Lists at or below this many rows render whole: nothing to gain, and find-in-page keeps working. */
const VIRTUALIZE_ABOVE = 120;
/** Rows rendered before the page's geometry is measured (first paint, jsdom, SSR). */
export const INITIAL_ROWS = 40;
const OVERSCAN = 12;
const ESTIMATE_PX = 44;

interface Range {
  first: number;
  last: number;
}

type Props<T> = {
  items: readonly T[];
  getKey: (item: T) => string | number;
  /** Renders one row: a `<tr>` inside `tbody`, an `<li>` inside `ul`. */
  renderItem: (item: T, index: number) => ReactNode;
  className?: string;
  estimateHeight?: number;
  virtualizeAbove?: number;
  /** Keys rendered even off screen, such as a row about to take focus. */
  pinned?: ReadonlySet<string | number>;
  /** Unmount a focused row again once focus leaves it. Only for rows that hold no local state. */
  releaseOnBlur?: boolean;
} & ({ as: "tbody"; columns: number } | { as: "ul"; columns?: never; "aria-label": string });

/** Offsets of each row's top, from measured heights or the estimate. */
function offsetsOf(count: number, heights: number[], estimate: number) {
  const tops = new Array<number>(count + 1);
  tops[0] = 0;
  for (let i = 0; i < count; i++) tops[i + 1] = tops[i]! + (heights[i] || estimate);
  return tops;
}

/** The first row whose bottom is below `y`. */
function rowAt(tops: number[], y: number) {
  let lo = 0;
  let hi = tops.length - 2;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (tops[mid + 1]! <= y) lo = mid + 1;
    else hi = mid;
  }
  return Math.max(0, lo);
}

/**
 * Renders long lists (Parts, the Send queue) one row per line against the page's own scroll
 * (GRE-2213). There is no inner scroll box: spacer rows stand in for rows off screen, so the
 * page scrolls as if every row were there. A row that held focus stays mounted, so an unsaved edit in it is never lost.
 */
export function VirtualizedPartsList<T>(props: Props<T>) {
  const { items, getKey, renderItem, className } = props;
  const estimate = props.estimateHeight ?? ESTIMATE_PX;
  const virtual = items.length > (props.virtualizeAbove ?? VIRTUALIZE_ABOVE);
  const container = useRef<HTMLTableSectionElement & HTMLUListElement>(null);
  const heights = useRef<number[]>([]);
  const rendered = useRef<number[]>([]);
  const [range, setRange] = useState<Range>({ first: 0, last: INITIAL_ROWS - 1 });
  const [, setMeasured] = useState(0);
  const [sticky, setSticky] = useState<ReadonlySet<string | number>>(() => new Set());

  const tops = offsetsOf(items.length, heights.current, estimate);

  /** Records the heights of the rows on screen; true when any changed. */
  const measure = useCallback(() => {
    const el = container.current;
    if (!el) return false;
    let changed = false;
    let row = 0;
    for (const child of Array.from(el.children)) {
      if ((child as HTMLElement).dataset.spacer !== undefined) continue;
      const index = rendered.current[row++];
      const height = child.getBoundingClientRect().height;
      if (
        index !== undefined &&
        height > 0 &&
        Math.abs((heights.current[index] ?? 0) - height) > 0.5
      ) {
        heights.current[index] = height;
        changed = true;
      }
    }
    return changed;
  }, []);

  const update = useCallback(() => {
    const el = container.current;
    if (!el || !virtual) return;
    // A changed height re-lays the spacers.
    if (measure()) setMeasured((n) => n + 1);
    const rect = el.getBoundingClientRect();
    const viewport = window.innerHeight || 0;
    const t = offsetsOf(items.length, heights.current, estimate);
    // The part of the list inside the viewport, in list coordinates.
    const top = Math.max(0, -rect.top);
    const bottom = Math.max(top, viewport - rect.top);
    const first = Math.max(0, rowAt(t, top) - OVERSCAN);
    const last = Math.min(items.length - 1, rowAt(t, bottom) + OVERSCAN);
    setRange((prev) => (prev.first === first && prev.last === last ? prev : { first, last }));
  }, [items.length, estimate, virtual, measure]);

  useEffect(() => {
    if (!virtual) return;
    let frame = 0;
    const schedule = () => {
      cancelAnimationFrame(frame);
      frame = requestAnimationFrame(update);
    };
    update();
    // Capture catches the page's scroll and any ancestor's, since scroll does not bubble.
    document.addEventListener("scroll", schedule, { capture: true, passive: true });
    window.addEventListener("resize", schedule, { passive: true });
    const observer = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(schedule);
    if (container.current) observer?.observe(container.current);
    return () => {
      cancelAnimationFrame(frame);
      document.removeEventListener("scroll", schedule, { capture: true });
      window.removeEventListener("resize", schedule);
      observer?.disconnect();
    };
  }, [update, virtual]);

  // Drop heights of rows the list no longer has.
  const length = useRef(items.length);
  if (length.current !== items.length) {
    length.current = items.length;
    heights.current = heights.current.slice(0, items.length);
  }

  // Drop sticky rows the list no longer has.
  const keys = items.map(getKey);
  const keysText = keys.join("\u0000");
  useEffect(() => {
    const live = new Set(keysText.split("\u0000"));
    setSticky((prev) => {
      const next = new Set([...prev].filter((key) => live.has(String(key))));
      return next.size === prev.size ? prev : next;
    });
  }, [keysText]);

  /** The key of the row holding `target`, or undefined. */
  const rowKey = (target: EventTarget | null) => {
    const el = container.current;
    let child = target as Element | null;
    while (child && child.parentElement !== el) child = child.parentElement;
    if (!el || !child || (child as HTMLElement).dataset.spacer !== undefined) return undefined;
    const rows = Array.from(el.children).filter(
      (c) => (c as HTMLElement).dataset.spacer === undefined,
    );
    const index = rendered.current[rows.indexOf(child)];
    return index === undefined ? undefined : keys[index];
  };

  const onFocus = (event: FocusEvent<HTMLElement>) => {
    if (!virtual) return;
    const key = rowKey(event.target);
    if (key === undefined) return;
    setSticky((prev) => (prev.has(key) ? prev : new Set(prev).add(key)));
  };

  const onBlur = (event: FocusEvent<HTMLElement>) => {
    if (!virtual || !props.releaseOnBlur) return;
    const key = rowKey(event.target);
    if (key === undefined || rowKey(event.relatedTarget) === key) return;
    setSticky((prev) => {
      if (!prev.has(key)) return prev;
      const next = new Set(prev);
      next.delete(key);
      return next;
    });
  };

  let indices: number[];
  if (!virtual) {
    indices = items.map((_, i) => i);
  } else {
    const shown = new Set<number>();
    const last = Math.min(range.last, items.length - 1);
    for (let i = Math.min(range.first, last); i <= last; i++) shown.add(i);
    const keep = new Set([...sticky, ...(props.pinned ?? [])]);
    if (keep.size > 0) keys.forEach((key, i) => keep.has(key) && shown.add(i));
    indices = [...shown].sort((a, b) => a - b);
  }
  rendered.current = indices;
  const renderedKey = virtual ? indices.join(",") : "";

  // Measure rows as they come on screen, before paint.
  useLayoutEffect(() => {
    if (!virtual || !measure()) return;
    setMeasured((n) => n + 1);
    update();
  }, [renderedKey, virtual, measure, update]);

  const spacer = (key: string, height: number) =>
    height <= 0 ? null : props.as === "tbody" ? (
      <tr key={key} data-spacer="" aria-hidden="true" className="pp-vlist-spacer">
        <td colSpan={props.columns} style={{ height }} />
      </tr>
    ) : (
      <li
        key={key}
        data-spacer=""
        aria-hidden="true"
        className="pp-vlist-spacer"
        style={{ height }}
      />
    );

  const rows: ReactNode[] = [];
  let at = 0;
  for (const index of indices) {
    if (index > at) rows.push(spacer(`gap-${at}`, tops[index]! - tops[at]!));
    rows.push(<Fragment key={getKey(items[index]!)}>{renderItem(items[index]!, index)}</Fragment>);
    at = index + 1;
  }
  if (at < items.length) rows.push(spacer(`gap-${at}`, tops[items.length]! - tops[at]!));

  const shared = {
    ref: container,
    className: ["pp-vlist", className].filter(Boolean).join(" "),
    onFocus,
    onBlur,
    "data-virtualized": virtual ? "" : undefined,
  };
  return props.as === "tbody" ? (
    <tbody {...shared}>{rows}</tbody>
  ) : (
    <ul {...shared} aria-label={props["aria-label"]}>
      {rows}
    </ul>
  );
}
