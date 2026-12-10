/**
 * Queue filters: view settings over the send queue. They live in component state only,
 * so they never write to the core and never reach any undo history.
 */

export const FILTER_KINDS = ["build", "printer", "kit", "order"] as const;
export type FilterKind = (typeof FILTER_KINDS)[number];

export const FILTER_LABELS: Record<FilterKind, string> = {
  build: "Build",
  printer: "Printer",
  kit: "Kit",
  order: "Order",
};

/** Each queue row's value for every filter: a stable key and the words shown for it. */
export type FilterValue = { key: string; label: string };
export type FilterRow = Record<FilterKind, FilterValue>;
export type Filters = Partial<Record<FilterKind, string>>;
export type FilterOption = FilterValue & { count: number };

export const NO_BUILD: FilterValue = { key: "none", label: "No Build" };
export const NO_KIT: FilterValue = { key: "none", label: "No kit" };
export const NO_ORDER: FilterValue = { key: "none", label: "No order" };

/** The order filter reads only the stored order field; a blank one counts as no order. */
export function orderValue(orderNumber: string | null | undefined): FilterValue {
  const order = orderNumber?.trim();
  return order ? { key: `order:${order}`, label: order } : NO_ORDER;
}

/** A Build's kit is the Library Source on its base layer. */
export function kitValue(
  layers: readonly { layer_type: string; project_id: number | null; project_name: string | null }[],
): FilterValue {
  const base = layers.find((layer) => layer.layer_type === "base" && layer.project_id !== null);
  if (!base || base.project_id === null) return NO_KIT;
  return { key: `source:${base.project_id}`, label: base.project_name ?? `Source #${base.project_id}` };
}

export function matches(row: FilterRow, filters: Filters, except?: FilterKind): boolean {
  return FILTER_KINDS.every(
    (kind) => kind === except || filters[kind] === undefined || row[kind].key === filters[kind],
  );
}

/**
 * The values a filter offers, with how many rows each would leave given the other active
 * filters. Values with no rows stay listed only when they are the active choice.
 */
export function filterOptions(rows: readonly FilterRow[], filters: Filters, kind: FilterKind): FilterOption[] {
  const options = new Map<string, FilterOption>();
  for (const row of rows) {
    const value = row[kind];
    const option = options.get(value.key) ?? { ...value, count: 0 };
    if (matches(row, filters, kind)) option.count += 1;
    options.set(value.key, option);
  }
  return [...options.values()]
    .filter((option) => option.count > 0 || option.key === filters[kind])
    .sort((a, b) => {
      const none = Number(a.key === "none") - Number(b.key === "none");
      return none || a.label.localeCompare(b.label, undefined, { numeric: true });
    });
}

export function plateCount(shown: number, total: number, filtered: boolean): string {
  const noun = total === 1 ? "plate" : "plates";
  return filtered ? `${shown} of ${total} ${noun}` : `${total} ${noun}`;
}
