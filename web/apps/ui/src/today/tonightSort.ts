import type { CheckoffResultList, FarmPrinterList } from "@print-partner/rust-client";
import type { QueuedSend } from "../core/sendQueue";
import { filled, loadedSlotFor, slotFromCore } from "../core/filament";

type CheckoffResult = CheckoffResultList["results"][number];
type FarmPrinter = FarmPrinterList["printers"][number];

/**
 * Tonight's severity tiers, most urgent first. Build tasks follow every tier, in the
 * server's rank (the Ranked tasks list). A running printer lands in `spool_light` only when
 * the core reports both the loaded spool's remaining grams and the print's grams, and the
 * spool holds less than the rest of the print needs.
 */
const TONIGHT_TIERS = ["failed", "paused", "bed_to_clear", "spool_light", "printing"] as const;
type Severity = (typeof TONIGHT_TIERS)[number];

/** The one next step a tile offers. It only navigates: every write it leads to asks first. */
interface NextAction {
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

const newest = (times: readonly (string | null | undefined)[]) =>
  Math.max(...times.map((at) => (at ? Date.parse(at) : -Infinity)));

/** When a result's print last ran, as far as it says: an upload can be started much later. */
const ranAt = (r: CheckoffResult) => newest([r.created_at, r.started_at, r.completed_at]);

/** The result on this printer in `state` that ran last, if any. */
function latest(
  results: readonly CheckoffResult[],
  printerId: string,
  state: CheckoffResult["state"],
) {
  return results
    .filter((r) => r.printer_id === printerId && r.state === state)
    .sort((a, b) => ranAt(b) - ranAt(a))[0];
}

const checkoffOf = (r: CheckoffResult | undefined) =>
  r ? `/builds/${r.profile_id}/checkoff` : "/farm";

/**
 * The `state` result for the printer's current print. When the printer names one, only that
 * one, even if this results read does not have it yet. A watching printer running a file it
 * names without a result runs a print Print Partner did not send: no result is its print.
 * Otherwise the `state` result that ran last.
 */
function current(
  results: readonly CheckoffResult[],
  p: FarmPrinter,
  state: CheckoffResult["state"],
): CheckoffResult | undefined {
  if (p.result_id != null) return results.find((r) => r.id === p.result_id && r.state === state);
  if (state === "watching" && filled(p.active_filename)) return undefined;
  return latest(results, p.id, state);
}

/**
 * The result of a failed printer's print. The core names no result once a print has failed, so
 * the failed result counts only when its print is the last one the printer is known to have
 * run. A cancelled print did not fail, so the failure is another print's.
 */
function failedResult(results: readonly CheckoffResult[], p: FarmPrinter) {
  const failed = current(results, p, "host_failed");
  if (!failed || p.result_id != null) return failed;
  if (failed.host_outcome === "cancelled") return undefined;
  if (filled(p.active_filename) && p.active_filename !== failed.filename) return undefined;
  const superseded = results.some(
    (r) => r.id !== failed.id && r.printer_id === p.id && ranAt(r) >= ranAt(failed),
  );
  return superseded ? undefined : failed;
}

/**
 * The send that printed a failed printer's plate: the only sent send in the queue with the
 * failed result's printer, Build and file that was queued before that result began. A result names no send, so a removed send never
 * counts and several matches give none. A send without Checkoff units has no result: it is never
 * the match, and a later one to that printer may be the print that failed, which gives none too.
 */
export function failedSend(
  results: readonly CheckoffResult[],
  p: FarmPrinter,
  sends: readonly QueuedSend[],
): QueuedSend | undefined {
  const failed = failedResult(results, p);
  if (!failed) return undefined;
  const sent = sends.filter(
    (send) =>
      (send.state === "done" || send.state === "error") &&
      send.unit_count > 0 &&
      newest([send.created_at]) <= Date.parse(failed.created_at) &&
      send.printer_id === p.id &&
      send.profile_id === failed.profile_id &&
      send.filename === failed.filename,
  );
  const [only] = sent;
  if (!only || sent.length > 1) return undefined;
  const maybeLater = sends.some(
    (send) =>
      send.printer_id === p.id &&
      send.unit_count === 0 &&
      (send.state === "done" || send.outcome_unknown) &&
      newest([send.updated_at, send.created_at]) >= ranAt(failed),
  );
  return maybeLater ? undefined : only;
}

/** "1 h 5 min", "12 min" or "under a minute". */
function durationText(seconds: number): string {
  const minutes = Math.floor(seconds / 60);
  if (minutes === 0) return "under a minute";
  const h = Math.floor(minutes / 60);
  const m = minutes % 60;
  return h === 0 ? `${m} min` : m === 0 ? `${h} h` : `${h} h ${m} min`;
}

/**
 * What the printer reports about its running print, as sentence tail: the file, progress,
 * start, elapsed and remaining time. Each part is left out when the core omits it.
 */
function runningFacts(p: FarmPrinter, verb: "running" | "paused"): string {
  const active = filled(p.active_filename);
  const file = active ? `${active} ${verb}` : `${verb === "paused" ? "its" : "a"} print ${verb}`;
  const progress = p.progress_percent == null ? "" : ` at ${p.progress_percent}%`;
  const times = [
    p.started_at ? `started ${p.started_at}` : null,
    p.elapsed_seconds != null ? `${durationText(p.elapsed_seconds)} in` : null,
    p.remaining_seconds != null ? `${durationText(p.remaining_seconds)} left` : null,
  ].filter((t) => t !== null);
  return `${file}${progress}${times.length ? `; ${times.join(", ")}` : ""}`;
}

interface LightSpool {
  spool: string;
  remaining: number;
  needed: number;
  filename: string;
}

/**
 * The loaded spool that cannot finish this print, or null. Needs the print's grams and its
 * filament from the Checkoff result, and that filament's slot with `remaining_grams`. The
 * grams still to print scale with the reported progress; with no progress, the whole print.
 */
function lightSpool(p: FarmPrinter, r: CheckoffResult | undefined): LightSpool | null {
  const filamentId = filled(r?.filament_color_id);
  if (!r || r.grams == null || !filamentId) return null;
  const slot = loadedSlotFor(p.loaded_filaments.map(slotFromCore), filamentId);
  if (!slot || slot.remainingGrams === null) return null;
  const left = p.progress_percent == null ? 100 : 100 - p.progress_percent;
  const needed = Math.ceil((r.grams * left) / 100);
  if (slot.remainingGrams >= needed) return null;
  return {
    spool: slot.spoolName ?? `Slot ${slot.slot}`,
    remaining: slot.remainingGrams,
    needed,
    filename: r.filename,
  };
}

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
    switch (p.state.display) {
      case "failed": {
        const r = current(results, p, "host_failed");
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
          why: `The printer reports ${runningFacts(p, "paused")}.`,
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
      case "printing": {
        const running = `The printer reports ${runningFacts(p, "running")}.`;
        const light = lightSpool(p, current(results, p, "watching"));
        items.push(
          light
            ? {
                ...base,
                severity: "spool_light",
                status: STATUS.spool_light,
                action: { label: "Swap spool", to: "/farm" },
                why: `${light.spool} has ${light.remaining} g left; the rest of ${light.filename} needs about ${light.needed} g. ${running}`,
              }
            : {
                ...base,
                severity: "printing",
                status: STATUS.printing,
                action: { label: "Inspect", to: "/farm" },
                why: running,
              },
        );
        break;
      }
      default:
        break;
    }
  }
  return items.sort(compareTonight);
}
