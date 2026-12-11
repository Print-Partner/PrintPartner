import type { CheckoffResultList, FilamentShortfalls } from "@print-partner/rust-client";
import { useQuery } from "@tanstack/react-query";
import { useId, type ReactNode } from "react";
import { checkoffQuery } from "../core/checkoff";
import { CancelPrintButton, useCancelPrint, type CancelTarget } from "../status/CancelPrintDialog";
import { MutationButton } from "../screen/ScreenTemplate";
import { filamentShortfallsQuery } from "./FilamentSection";
import { filled, slotFromCore } from "../core/filament";
import {
  checkFilament,
  gramsOf,
  requiredFromNeed,
  runOutText,
  stockFromNeed,
  warningText,
  type FilamentCheck,
  type FilamentWarning,
  type RequiredFilament,
} from "./filamentWarnings";
import type { SendPrinter } from "./sends";
import { VirtualizedPartsList } from "../screen/VirtualizedPartsList";
import "./job-parts.css";

type Job = CheckoffResultList["results"][number];
type Need = Extract<FilamentShortfalls, { kind: "ready" }>["filaments"][number];

const failed = (job: Job) => job.state === "host_failed" || job.host_outcome === "failed";
/** Jobs the panel shows: running ones and ones the printer reported failed. */
const shownJob = (job: Job) => job.state === "watching" || failed(job);

interface PlatePart {
  partId: number;
  filename: string;
  units: number;
}

/** The plate's Parts, one line per Part, in the order the plate lists them. */
function platePartsOf(job: Job): PlatePart[] {
  const byId = new Map<number, PlatePart>();
  for (const unit of job.units) {
    const row = byId.get(unit.part_id);
    if (row) row.units += 1;
    else
      byId.set(unit.part_id, {
        partId: unit.part_id,
        filename: unit.part_filename ?? `Part ${unit.part_id}`,
        units: 1,
      });
  }
  return [...byId.values()];
}

/**
 * Grams this plate needs on one filament: each Part's recorded grams per remaining unit times
 * the units on the plate. Null when any Part on it has no recorded grams.
 */
function plateGrams(need: Need, parts: PlatePart[]): number | null {
  let total = 0;
  for (const part of parts) {
    const row = need.parts.find((p) => p.part_id === part.partId);
    if (!row) continue;
    const grams = gramsOf(row.grams_needed);
    if (grams === null || row.remaining_units === 0) return null;
    total += (grams / row.remaining_units) * part.units;
  }
  return Math.round(total);
}

/**
 * The plate's own filament from its Checkoff result, when the result records it. Its grams
 * are the plate's, so they beat an estimate from the Build's remaining grams.
 */
function requiredFromJob(job: Job): RequiredFilament | null {
  const filamentId = filled(job.filament_color_id);
  if (!filamentId) return null;
  return {
    filamentId,
    label: filled(job.filament_label) ?? "",
    material: filled(job.material),
    color: filled(job.color_hex),
    gramsNeeded: job.grams ?? null,
  };
}

function checksFor(
  job: Job,
  parts: PlatePart[],
  printer: SendPrinter | undefined,
  shortfalls: FilamentShortfalls | undefined,
): FilamentCheck[] | "unknown" {
  const loaded = printer ? printer.loaded_filaments.map(slotFromCore) : null;
  const own = requiredFromJob(job);
  const ready = shortfalls?.kind === "ready" ? shortfalls : null;
  const ids = new Set(parts.map((p) => p.partId));
  const needs = ready ? ready.filaments.filter((f) => f.parts.some((p) => ids.has(p.part_id))) : [];
  if (needs.length === 0) {
    if (!own) return "unknown";
    return [
      checkFilament(own, loaded, {
        kind: "unknown",
        reason: ready
          ? "Spoolman has no row for this filament"
          : shortfalls?.kind === "no_accepted_plan"
            ? "The Build has no accepted Plan, so its stock is not read"
            : "Spoolman stock is not read yet",
      }),
    ];
  }
  return needs.map((need) => {
    const required = requiredFromNeed(need, plateGrams(need, parts));
    const mine = own?.filamentId === need.filament_color_id ? own : null;
    return checkFilament(
      mine
        ? {
            ...required,
            material: required.material ?? mine.material,
            color: required.color ?? mine.color,
            gramsNeeded: mine.gramsNeeded ?? required.gramsNeeded,
          }
        : required,
      loaded,
      stockFromNeed(need, false),
    );
  });
}

/** The plate's filament as its result records it: label, material and color, or Unknown. */
function filamentOf(job: Job): string {
  const facts = [job.filament_label, job.material, job.color_hex]
    .map(filled)
    .filter((f) => f !== null);
  return facts.length > 0 ? facts.join(" · ") : "Unknown";
}

const gramsOfJob = (job: Job) =>
  job.grams == null ? "Unknown" : `${job.grams} g${job.grams_basis ? ` (${job.grams_basis})` : ""}`;

const STATUS: Record<Job["state"], string> = {
  watching: "Printing",
  awaiting_verify: "Finished, waiting for checkoff",
  host_failed: "Failed on the printer",
  dismissed: "Dismissed",
  verified: "Checked off",
};

const unknownKind = (w: FilamentWarning) =>
  w.kind === "loaded_unknown" || w.kind === "stock_unknown" || w.kind === "spoolman_off";

function Warnings({
  checks,
  spoolmanOff,
}: {
  checks: FilamentCheck[] | "unknown";
  spoolmanOff: boolean;
}) {
  if (spoolmanOff) {
    return (
      <ul className="pp-job-warnings" aria-label="Filament warnings">
        <li data-kind="unknown">Spoolman off: stock and run-out are not checked.</li>
      </ul>
    );
  }
  if (checks === "unknown") {
    return (
      <ul className="pp-job-warnings" aria-label="Filament warnings">
        <li data-kind="unknown">
          Filament: Unknown. No accepted Plan names this plate's filament.
        </li>
      </ul>
    );
  }
  const lines = checks.flatMap((check) =>
    check.warnings.map((w) => ({ text: warningText(w), unknown: unknownKind(w) })),
  );
  if (lines.length === 0) return null;
  return (
    <ul className="pp-job-warnings" aria-label="Filament warnings">
      {lines.map((line) => (
        <li key={line.text} data-kind={line.unknown ? "unknown" : "warning"}>
          {line.text}
        </li>
      ))}
    </ul>
  );
}

function runOutSummary(checks: FilamentCheck[] | "unknown", spoolmanOff: boolean) {
  if (spoolmanOff) return "Spoolman off";
  if (checks === "unknown") return "Unknown";
  return checks.map((c) => runOutText(c.runOut)).join("; ");
}

function JobCard({
  job,
  printer,
  shortfalls,
  onRefreshStock,
  onCancel,
}: {
  job: Job;
  printer: SendPrinter | undefined;
  shortfalls: FilamentShortfalls | undefined;
  onRefreshStock: () => void;
  onCancel: (target: CancelTarget & { job: NonNullable<CancelTarget["job"]> }) => void;
}) {
  const headingId = useId();
  const parts = platePartsOf(job);
  const spoolmanOff = shortfalls?.kind === "module_off";
  const checks = checksFor(job, parts, printer, shortfalls);
  const stockActions = checks !== "unknown" && checks.some((c) => c.stockActions);
  const isFailed = failed(job);
  return (
    <article className="pp-job" aria-labelledby={headingId} data-failed={isFailed ? "" : undefined}>
      <h3 id={headingId}>
        {isFailed ? "Failed plate" : "Printing plate"}: {job.filename}
      </h3>
      <dl className="pp-job-summary">
        <div>
          <dt>Printer</dt>
          <dd>{printer?.name ?? job.printer_id}</dd>
        </div>
        <div>
          <dt>Status</dt>
          <dd>{STATUS[job.state]}</dd>
        </div>
        <div>
          <dt>Units</dt>
          <dd>{job.unit_count}</dd>
        </div>
        <div>
          <dt>Filament</dt>
          <dd>{filamentOf(job)}</dd>
        </div>
        <div>
          <dt>Grams</dt>
          <dd>{gramsOfJob(job)}</dd>
        </div>
        <div>
          <dt>Loaded spool run-out</dt>
          <dd>{runOutSummary(checks, spoolmanOff)}</dd>
        </div>
      </dl>
      <Warnings checks={checks} spoolmanOff={spoolmanOff} />
      {job.state === "watching" && (
        <CancelPrintButton
          target={{
            printerId: job.printer_id,
            printerName: printer?.name ?? job.printer_id,
            kind: printer?.integration?.kind ?? null,
            execution: printer?.state.execution ?? "unknown",
            progress: printer?.progress_percent ?? null,
            job: { filename: job.filename, units: job.units },
          }}
          onOpen={onCancel}
        />
      )}
      {stockActions && <MutationButton onClick={onRefreshStock}>Refresh stock</MutationButton>}
      {parts.length === 0 ? (
        <p className="pp-muted">This plate lists no Parts.</p>
      ) : (
        <VirtualizedPartsList
          as="ul"
          className="pp-job-part-list"
          aria-label={`Parts on ${job.filename}`}
          items={parts}
          getKey={(p) => p.partId}
          renderItem={(p) => (
            <li>
              <span>{p.filename}</span>
              <span className="num">
                {p.units} {p.units === 1 ? "unit" : "units"}
              </span>
            </li>
          )}
        />
      )}
    </article>
  );
}

/**
 * Job & Parts on the Production tab (GRE-2213): each running or failed print of this Build,
 * its printer and status, filament warnings, and the plate's Parts shown inline. A failed
 * plate's Parts need no extra click. Reads only; nothing here sends or retries a print.
 */
export function JobPartsPanel({
  build,
  printers,
}: {
  build: number;
  printers: Map<string, SendPrinter>;
}) {
  const headingId = useId();
  const jobs = useQuery({
    ...checkoffQuery,
    select: (data) =>
      data.results
        .filter((job) => job.profile_id === build && shownJob(job))
        // Failed plates first: they need the owner.
        .sort((a, b) => Number(failed(b)) - Number(failed(a))),
  });
  const list = jobs.data ?? [];
  const shortfalls = useQuery({ ...filamentShortfallsQuery(build), enabled: list.length > 0 });
  // The dialog outlives its card: a cancelled plate leaves this list on the next read.
  const cancel = useCancelPrint();
  let body: ReactNode = null;
  if (jobs.isError && !jobs.data) {
    body = <p className="pp-muted">Could not read this Build's prints: {jobs.error.message}.</p>;
  } else if (list.length > 0) {
    body = (
      <section aria-labelledby={headingId} className="pp-job-parts">
        <h2 id={headingId}>Job &amp; Parts</h2>
        {shortfalls.isError && (
          <p className="pp-muted">
            Filament: Unknown. Could not read Spoolman: {shortfalls.error.message}.
          </p>
        )}
        {list.map((job) => (
          <JobCard
            key={job.id}
            job={job}
            printer={printers.get(job.printer_id)}
            shortfalls={shortfalls.data}
            onRefreshStock={() => void shortfalls.refetch({ cancelRefetch: false })}
            onCancel={cancel.open}
          />
        ))}
      </section>
    );
  }
  // One shape in every state, so the open dialog is never remounted.
  return (
    <>
      {body}
      {cancel.dialog}
    </>
  );
}
