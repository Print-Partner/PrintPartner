import type { CheckoffResultList, FarmPrinterList } from "@print-partner/rust-client";

type CheckoffResult = CheckoffResultList["results"][number];
type FarmPrinter = FarmPrinterList["printers"][number];

/**
 * Tonight's severity tiers, most urgent first. Build tasks follow every tier, in the
 * server's rank (the Ranked tasks list). `spool_light` has no source yet: the printer
 * read carries loaded filament but no spool weight, so no printer lands in it until the
 * core reports one.
 */
export const TONIGHT_TIERS = [
  "failed",
  "paused",
  "bed_to_clear",
  "spool_light",
  "printing",
] as const;
export type Severity = (typeof TONIGHT_TIERS)[number];

/** The one next step a tile offers. It only navigates: every write it leads to asks first. */
export interface NextAction {
  label: "Re-queue" | "Clear bed" | "Swap spool" | "Inspect";
  to: string;
}

/** One printer on Tonight: its tier, the word that names it, its next step and why. */
export interface TonightItem {
  id: string;
  printer: string;
  severity: Severity;
  status: string;
  action: NextAction;
  /** Built only from what the core reported. */
  why: string;
}

const STATUS: Record<Severity, string> = {
  failed: "Failed",
  paused: "Paused",
  bed_to_clear: "Bed to clear",
  spool_light: "Spool too light",
  printing: "Printing",
};

const tierIndex = (s: Severity) => TONIGHT_TIERS.indexOf(s);

/** Most severe tier first; inside a tier, by printer name, then id so the order is stable. */
export function compareTonight(a: TonightItem, b: TonightItem): number {
  return (
    tierIndex(a.severity) - tierIndex(b.severity) ||
    a.printer.localeCompare(b.printer) ||
    a.id.localeCompare(b.id)
  );
}

const REASON_TEXT: Record<NonNullable<FarmPrinter["reason"]>, string> = {
  not_set_up: "the printer is not set up",
  integration_missing: "its integration is missing",
  monitoring_disabled: "monitoring is off for it",
  monitoring_not_supported: "its integration cannot report status",
  awaiting_status: "it has not reported a status yet",
  unreachable: "Print Partner could not reach it",
};

const heard = (p: FarmPrinter) =>
  p.last_heard_at ? ` Last heard ${p.last_heard_at}.` : " Never heard from.";

/** The newest result on this printer in `state`, if any. */
function latest(
  results: readonly CheckoffResult[],
  printerId: string,
  state: CheckoffResult["state"],
) {
  return results
    .filter((r) => r.printer_id === printerId && r.state === state)
    .sort((a, b) => b.created_at.localeCompare(a.created_at))[0];
}

const checkoffOf = (r: CheckoffResult | undefined) =>
  r ? `/builds/${r.profile_id}/checkoff` : "/farm";

/**
 * One tile per printer that needs someone tonight, from the printer read and the Checkoff
 * results. Ready printers and ones the app does not watch (not set up, manual, unknown)
 * are left out.
 */
export function tonightItems(
  printers: readonly FarmPrinter[],
  results: readonly CheckoffResult[],
): TonightItem[] {
  const items: TonightItem[] = [];
  for (const p of printers) {
    const base = { id: p.id, printer: p.name };
    const progress = p.progress_percent === null ? "" : ` at ${p.progress_percent}%`;
    switch (p.state.display) {
      case "failed": {
        const r = latest(results, p.id, "host_failed");
        items.push({
          ...base,
          severity: "failed",
          status: STATUS.failed,
          action: { label: "Re-queue", to: checkoffOf(r) },
          why: r
            ? `The printer reported ${r.filename} as ${r.host_outcome ?? "failed"}.`
            : "The printer reported a failed print.",
        });
        break;
      }
      case "unreachable":
        items.push({
          ...base,
          severity: "failed",
          status: "Unreachable",
          action: { label: "Inspect", to: "/farm" },
          why: `Unreachable: ${REASON_TEXT[p.reason ?? "unreachable"]}.${heard(p)}`,
        });
        break;
      case "paused":
        items.push({
          ...base,
          severity: "paused",
          status: STATUS.paused,
          action: { label: "Inspect", to: "/farm" },
          why: `The printer reports its print paused${progress}.`,
        });
        break;
      case "bed_to_clear": {
        const r = latest(results, p.id, "awaiting_verify");
        items.push({
          ...base,
          severity: "bed_to_clear",
          status: STATUS.bed_to_clear,
          action: { label: "Clear bed", to: checkoffOf(r) },
          why: r
            ? `${r.filename} finished${r.completed_at ? ` ${r.completed_at}` : ""} and its units wait for a check.`
            : "The printer reports its bed needs clearing.",
        });
        break;
      }
      case "printing":
        items.push({
          ...base,
          severity: "printing",
          status: STATUS.printing,
          action: { label: "Inspect", to: "/farm" },
          why: `The printer reports a print running${progress}.`,
        });
        break;
      default:
        break;
    }
  }
  return items.sort(compareTonight);
}
