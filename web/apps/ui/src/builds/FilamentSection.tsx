import type { DeductionView, FilamentShortfalls } from "@print-partner/rust-client";
import { useQuery } from "@tanstack/react-query";
import { useId, type ReactNode } from "react";
import { deductionsQuery } from "../core/deductions";
import { useModule } from "../core/modules";
import { readCore } from "../core/rust";
import { useSpoolJoin } from "../core/spools";
import { useConnection } from "../frame/connection";
import { LoadedAt, ModuleOff, MutationButton } from "../screen/ScreenTemplate";
import { DeductionFact, DeductionNotices, newestOnSpools } from "./FilamentDeductions";
import { slotFromCore, type LoadedSlot } from "../core/filament";
import { checkFilament, requiredFromNeed, stockFromNeed, warningText } from "./filamentWarnings";
import { sendPrintersQuery, type SendPrinter } from "./sends";
import "./job-parts.css";

type Filament = Extract<FilamentShortfalls, { kind: "ready" }>["filaments"][number];
type Needed = Filament["grams_needed"];
type Available = Filament["grams_available"];

/**
 * `GET /api/v2/plans/{id}/filament-shortfalls`. Every read asks Spoolman, so it runs when
 * the Overview opens and when the owner presses Refresh, never on a timer or on focus.
 */
export const filamentShortfallsQuery = (id: number) => ({
  queryKey: ["core", "filament-shortfalls", id],
  queryFn: ({ signal }: { signal: AbortSignal }) =>
    readCore("readFilamentShortfalls", { id }, signal),
  refetchOnReconnect: false,
  // A retry would ask Spoolman again; the owner presses Retry instead.
  retry: false,
});

const NEED_UNKNOWN: Record<Extract<Needed, { kind: "unknown" }>["reason"], string> = {
  grams_not_recorded: "no print of this Build has recorded its grams",
  part_not_printed: "a Part has no print with recorded grams",
};

const STOCK_UNKNOWN: Record<Extract<Available, { kind: "unknown" }>["reason"], string> = {
  not_spoolman: "this filament is not from Spoolman",
  integration_missing: "the Spoolman integration it names is not set up",
  integration_disabled: "its Spoolman integration is turned off",
  unreachable: "Spoolman could not be reached",
  filament_missing: "Spoolman has no filament with this ID",
  spool_weight_missing: "a spool of it reports no remaining weight",
};

const count = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`;

/** The grams still needed and where the number comes from, or why it is not known. */
export function neededText(needed: Needed): { value: string; basis: string } {
  switch (needed.kind) {
    case "measured":
      return {
        value: `${needed.grams} g`,
        basis: `measured over ${count(needed.job_count, "print", "prints")}`,
      };
    case "estimated":
      return {
        value: `${needed.grams} g`,
        basis: needed.reason
          ? "slicer estimate; a printer's measured length could not be turned into grams"
          : "slicer estimate",
      };
    case "unknown":
      return { value: "Not known yet", basis: NEED_UNKNOWN[needed.reason] };
  }
}

/** Spoolman's grams and spool count, or why stock is not known. Never "0 g" for unknown. */
export function stockText(available: Available): { value: string; basis: string } {
  if (available.kind === "unknown") {
    return { value: "Not known", basis: STOCK_UNKNOWN[available.reason] };
  }
  const spools = available.spool_ids.length;
  return {
    value: `${available.grams} g`,
    basis: spools === 0 ? "no spools" : `on ${count(spools, "spool", "spools")}`,
  };
}

/** The filament's name: Spoolman's or the catalog label, else its filament ID. */
function filamentName(filament: Filament): string {
  const label = filament.label.trim();
  if (label) return label;
  return filament.filament_color_id || "No filament chosen";
}

function Status({ filament }: { filament: Filament }) {
  // An unknown side never shows "Short", whatever the status says.
  const known =
    filament.grams_needed.kind !== "unknown" && filament.grams_available.kind !== "unknown";
  if (!known || filament.status.kind === "unknown") return <>Not known</>;
  if (filament.status.kind === "short") {
    return <span className="pp-tag pp-tag-flush">Short by {filament.status.short_grams} g</span>;
  }
  return <>Enough</>;
}

function Amount({ term, text }: { term: string; text: { value: string; basis: string } }) {
  return (
    <div className="pp-fact">
      <dt>{term}</dt>
      <dd>
        {text.value}
        <span className="pp-fact-detail">{text.basis}</span>
      </dd>
    </div>
  );
}

/** "slot 2", plus the spool's name and grams left when the core reports them. */
function slotWords(slot: LoadedSlot): string {
  const spool = [
    slot.spoolName,
    slot.remainingGrams === null ? null : `${slot.remainingGrams} g left`,
  ].filter((f) => f !== null);
  return `slot ${slot.slot}${spool.length ? ` (${spool.join(", ")})` : ""}`;
}

/** Printers the Farm read answered, or why not: `off` hides the fact entirely. */
type Loaded = { kind: "off" } | { kind: "unknown" } | { kind: "read"; printers: SendPrinter[] };

/**
 * Which printers hold this filament now (GRE-2213). A printer that reports a slot without a
 * filament leaves the answer Unknown; it never reads as "not loaded".
 */
function LoadedFact({ filament, loaded }: { filament: Filament; loaded: Loaded }) {
  if (loaded.kind === "off") return null;
  let value: string;
  let basis: string;
  let warning = false;
  if (loaded.kind === "unknown") {
    value = "Unknown";
    basis = "the printer read has not answered";
  } else {
    const required = requiredFromNeed(filament);
    const checks = loaded.printers.map((printer) => ({
      printer,
      check: checkFilament(
        required,
        printer.loaded_filaments.map(slotFromCore),
        stockFromNeed(filament, false),
      ),
    }));
    const holding = checks.filter(({ check }) => check.match);
    if (holding.length > 0) {
      value = holding
        .map(({ printer, check }) => `${printer.name}, ${slotWords(check.match!)}`)
        .join("; ");
      basis = "loaded now";
    } else if (checks.length === 0) {
      value = "Unknown";
      basis = "no printers are set up";
    } else if (
      checks.some(({ check }) => check.warnings.some((w) => w.kind === "loaded_unknown"))
    ) {
      value = "Unknown";
      basis = "a printer reports no filament for a slot";
    } else {
      value = "Not loaded";
      warning = true;
      basis = checks
        .map(({ printer, check }) => {
          const wrong = check.warnings.find((w) => w.kind === "wrong_loaded");
          return wrong ? `${printer.name}: ${warningText(wrong)}` : printer.name;
        })
        .join(" ");
    }
  }
  return (
    <div className="pp-fact">
      <dt>Loaded</dt>
      <dd>
        <span className={warning ? "pp-loaded-warning" : undefined}>{value}</span>
        <span className="pp-fact-detail">{basis}</span>
      </dd>
    </div>
  );
}

/** The Farm's printers and their loaded slots, read once the shortfalls answered `ready`. */
function useLoaded(ready: boolean): Loaded {
  const farmOn = useModule("farm")?.state === "on";
  const printers = useQuery({
    ...sendPrintersQuery,
    enabled: farmOn && ready,
    select: useSpoolJoin(farmOn && ready),
  });
  if (!farmOn) return { kind: "off" };
  return printers.data ? { kind: "read", printers: printers.data.printers } : { kind: "unknown" };
}

function FilamentRow({
  filament,
  deductions,
  loaded,
}: {
  filament: Filament;
  deductions: DeductionView[];
  loaded: Loaded;
}) {
  const nameId = useId();
  const name = filamentName(filament);
  const available = filament.grams_available;
  const deduction =
    available.kind === "spoolman" ? newestOnSpools(deductions, available.spool_ids) : undefined;
  return (
    <li aria-labelledby={nameId}>
      <h3 id={nameId}>{name}</h3>
      <dl className="pp-facts pp-filament-facts">
        <Amount term="Needed" text={neededText(filament.grams_needed)} />
        <Amount term="In Spoolman" text={stockText(filament.grams_available)} />
        <div className="pp-fact">
          <dt>Status</dt>
          <dd>
            <Status filament={filament} />
          </dd>
        </div>
        <LoadedFact filament={filament} loaded={loaded} />
        {deduction && <DeductionFact deduction={deduction} />}
      </dl>
      <ul className="pp-filament-parts" aria-label={`Parts on ${name}`}>
        {filament.parts.map((part) => (
          <li key={part.part_id}>
            {part.filename}{" "}
            <span className="pp-muted">
              {count(part.remaining_units, "unit left", "units left")}
            </span>
          </li>
        ))}
      </ul>
    </li>
  );
}

function Body({
  data,
  deductions,
  loaded,
}: {
  data: FilamentShortfalls;
  deductions: DeductionView[];
  loaded: Loaded;
}) {
  switch (data.kind) {
    case "module_off":
      return (
        <ModuleOff
          module="Spoolman"
          wouldShow="the filament this Build still needs beside what Spoolman holds"
          where="the Overview"
        />
      );
    case "no_accepted_plan":
      return <p>No accepted Plan yet.</p>;
    case "ready":
      return (
        <>
          <DeductionNotices rows={deductions} />
          {data.filaments.length === 0 ? (
            <p>Nothing left to print.</p>
          ) : (
            <ul className="pp-filaments" aria-label="Filaments">
              {data.filaments.map((filament) => (
                <FilamentRow
                  key={filament.filament_color_id}
                  filament={filament}
                  deductions={deductions}
                  loaded={loaded}
                />
              ))}
            </ul>
          )}
        </>
      );
  }
}

/**
 * The Overview's Filament section (GRE-1102): Spoolman shortfalls for the accepted Plan and
 * this Build's deductions. It loads on its own, so the rest of the Overview never waits for
 * Spoolman. The deduction list is read only after the shortfall read answered `ready`, so
 * with the Module off the section never asks for it.
 */
export function FilamentSection({ id }: { id: number }) {
  const headingId = useId();
  const offline = useConnection() === "offline";
  const query = useQuery(filamentShortfallsQuery(id));
  const data = query.data;
  const ready = data?.kind === "ready";
  const deductions = useQuery({
    ...deductionsQuery,
    enabled: ready,
    select: (list) => list.deductions.filter((row) => row.profile_id === id),
  });
  const loaded = useLoaded(ready);
  const refresh = async () => {
    // A read that turns `ready` enables the deduction query, and that reads by itself.
    const wasReady = ready;
    const read = await query.refetch({ cancelRefetch: false });
    if (wasReady && read.data?.kind === "ready") void deductions.refetch({ cancelRefetch: false });
  };
  let status: ReactNode = null;
  if (query.isFetching) {
    status = <span className="pp-muted">Reading Spoolman</span>;
  } else if (offline && !data) {
    status = "Not loaded yet.";
  } else if (query.isError && !offline) {
    status = (
      <>
        {data ? "Could not refresh" : "Could not load"}: {query.error.message}.{" "}
        {data && <LoadedAt prefix="Showing numbers read" at={query.dataUpdatedAt} />}
      </>
    );
  } else if (data?.kind === "ready") {
    status = <LoadedAt prefix="Read" at={query.dataUpdatedAt} />;
  }
  return (
    <section aria-labelledby={headingId} className="pp-filament-section">
      <h2 id={headingId}>Filament</h2>
      {data?.kind !== "module_off" && (
        <p className="pp-muted">
          Checking off a linked print deducts its filament from the Part's pinned spool in Spoolman.
        </p>
      )}
      <p className="pp-filament-status">
        <span role="status">{status}</span>{" "}
        <MutationButton onClick={() => void refresh()}>
          {query.isError && !offline ? "Retry" : "Refresh"}
        </MutationButton>
      </p>
      {ready && deductions.isError && (
        <p className="pp-muted">Could not read deductions: {deductions.error.message}.</p>
      )}
      {data && <Body data={data} deductions={(ready && deductions.data) || []} loaded={loaded} />}
    </section>
  );
}
