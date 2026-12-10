import { useRef, useState, type RefObject } from "react";
import { FilterMenu } from "./FilterMenu";
import {
  FILTER_KINDS,
  FILTER_LABELS,
  filterOptions,
  matches,
  plateCount,
  type FilterKind,
  type FilterRow,
  type Filters,
} from "./queueFilters";

const ALL_TEXT: Record<FilterKind, string> = {
  build: "All Builds",
  printer: "All printers",
  kit: "All kits",
  order: "All orders",
};

/**
 * The Queue's filter chips: one menu button per filter, a chip with its own clear button
 * for each active filter, and "Clear filters". Each change is announced once, politely,
 * with the new count. Clearing keeps focus on the row.
 */
export function QueueFilterRow({
  rows,
  shown,
  filters,
  onChange,
  kitsLoading,
  onKitsWanted,
}: {
  rows: readonly FilterRow[];
  shown: number;
  filters: Filters;
  onChange: (filters: Filters) => void;
  kitsLoading: boolean;
  onKitsWanted: () => void;
}) {
  const [announcement, setAnnouncement] = useState("");
  const buttons = useRef<Record<FilterKind, RefObject<HTMLButtonElement | null>>>({
    build: { current: null },
    printer: { current: null },
    kit: { current: null },
    order: { current: null },
  }).current;
  const active = FILTER_KINDS.filter((kind) => filters[kind] !== undefined);
  const labelOf = (kind: FilterKind, key: string) =>
    rows.find((row) => row[kind].key === key)?.[kind].label ?? key;

  const apply = (next: Filters, said: string) => {
    onChange(next);
    const count = rows.filter((row) => matches(row, next)).length;
    setAnnouncement(`${said}. ${plateCount(count, rows.length, Object.keys(next).length > 0)}.`);
  };
  const set = (kind: FilterKind, key: string | undefined) => {
    const next = { ...filters };
    if (key === undefined) delete next[kind];
    else next[kind] = key;
    const name = FILTER_LABELS[kind].toLowerCase();
    apply(next, key === undefined ? `Cleared ${name} filter` : `Filter ${name} ${labelOf(kind, key)}`);
  };

  return (
    <div className="pp-filter-row" role="group" aria-label="Queue filters">
      <div className="pp-filter-controls">
        {FILTER_KINDS.map((kind) => (
          <FilterMenu
            key={kind}
            label={FILTER_LABELS[kind]}
            allText={ALL_TEXT[kind]}
            buttonRef={buttons[kind]}
            active={filters[kind]}
            options={kind === "kit" && kitsLoading ? "loading" : filterOptions(rows, filters, kind)}
            onOpen={kind === "kit" ? onKitsWanted : undefined}
            onPick={(key) => set(kind, key)}
          />
        ))}
      </div>
      {active.length > 0 && (
        <ul className="pp-filter-chips" aria-label="Active filters">
          {active.map((kind) => {
            const label = `${FILTER_LABELS[kind]}: ${labelOf(kind, filters[kind] ?? "")}`;
            return (
              <li key={kind} className="pp-filter-chip">
                <span>{label}</span>
                <button
                  type="button"
                  className="pp-filter-chip-clear"
                  aria-label={`Clear ${label}`}
                  onClick={() => {
                    set(kind, undefined);
                    buttons[kind].current?.focus();
                  }}
                >
                  ×
                </button>
              </li>
            );
          })}
          <li>
            <button
              type="button"
              className="pp-button"
              onClick={() => {
                apply({}, "Cleared filters");
                buttons[FILTER_KINDS[0]].current?.focus();
              }}
            >
              Clear filters
            </button>
          </li>
        </ul>
      )}
      <p className="pp-filter-count num">{plateCount(shown, rows.length, active.length > 0)}</p>
      <p role="status" aria-live="polite" className="pp-visually-hidden">
        {announcement}
      </p>
    </div>
  );
}
