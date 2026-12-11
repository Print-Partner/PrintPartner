import type { FleetSpoolList } from "@print-partner/rust-client";
import { useQuery } from "@tanstack/react-query";
import { useId, useState } from "react";
import { Link } from "react-router";
import { spoolsQuery, type FleetSpool } from "../core/spools";
import { LoadedAt, ModuleOff } from "../screen/ScreenTemplate";
import "./fleet-spools.css";

type Integration = Extract<FleetSpoolList, { kind: "ready" }>["integrations"][number];

const STATUS_WORDS: Readonly<Record<Integration["status"], string>> = {
  read: "Read",
  disabled: "Disabled, not contacted",
  unreachable: "Unreachable, its spools are not listed",
};

const NOT_RECORDED = "Not recorded";

/** Spoolman's name for the spool, else its id from the spool reference. */
export const spoolTitle = (spool: FleetSpool) =>
  spool.name?.trim() || `Spool ${spool.spool_id.split(":").pop()}`;

/** "620 g of 1000 g"; an unknown weight is "Not recorded", never zero. Null when both are unknown. */
function gramsText(spool: FleetSpool): string | null {
  const left = spool.remaining_grams;
  const start = spool.initial_grams;
  if (left === null) return start === null ? null : `${NOT_RECORDED} (of ${start} g)`;
  return start === null ? `${left} g` : `${left} g of ${start} g`;
}

/** Spoolman's colour as CSS, with or without its `#`; null when it is not a hex colour. */
const cssHex = (hex: string | null) =>
  hex && /^#?([0-9a-f]{3}|[0-9a-f]{6}|[0-9a-f]{8})$/i.test(hex.trim())
    ? `#${hex.trim().replace(/^#/, "")}`
    : null;

/** Text a search matches: every fact the row shows. */
const haystack = (spool: FleetSpool) =>
  [
    spool.name,
    spool.vendor,
    spool.material,
    spool.color_hex,
    spool.location,
    spool.lot_nr,
    spool.comment,
    spool.spool_id,
    ...spool.loaded_on.map((s) => s.printer_name),
  ]
    .filter((f) => f !== null)
    .join(" ")
    .toLowerCase();

function SpoolRow({ spool }: { spool: FleetSpool }) {
  const titleId = useId();
  const color = cssHex(spool.color_hex);
  const fact = (term: string, value: string | null) => (
    <div>
      <dt>{term}</dt>
      <dd>{value?.trim() || <span className="pp-muted">{NOT_RECORDED}</span>}</dd>
    </div>
  );
  return (
    <li className="pp-spool" aria-labelledby={titleId}>
      <h3 id={titleId}>
        <span
          className="pp-filament-swatch"
          aria-hidden="true"
          style={color ? { background: color } : undefined}
        />
        {spoolTitle(spool)}
      </h3>
      <dl className="pp-spool-facts">
        {fact("Material", [spool.vendor, spool.material].filter(Boolean).join(" ") || null)}
        {fact("Color", spool.color_hex)}
        {fact("Grams left", gramsText(spool))}
        {fact("Location", spool.location)}
        {fact("Lot", spool.lot_nr)}
      </dl>
      {spool.loaded_on.length > 0 ? (
        <ul className="pp-spool-slots" aria-label="Loaded on">
          {spool.loaded_on.map((s) => (
            <li key={`${s.printer_id}:${s.slot}`} className="pp-spool-slot">
              {s.printer_name}, slot {s.slot}
            </li>
          ))}
        </ul>
      ) : (
        <p className="pp-muted pp-spool-unloaded">Not loaded on a printer</p>
      )}
    </li>
  );
}

function Integrations({ integrations }: { integrations: readonly Integration[] }) {
  if (integrations.length === 0) {
    return (
      <p>
        No Spoolman integration is set up.{" "}
        <Link to="/settings#integrations" className="pp-link">
          Add one in Settings
        </Link>
      </p>
    );
  }
  return (
    <ul className="pp-spool-integrations" aria-label="Spoolman integrations">
      {integrations.map((i) => (
        <li key={i.id} data-status={i.status}>
          <span className="pp-spool-integration-id">{i.id}</span>: {STATUS_WORDS[i.status]}
        </li>
      ))}
    </ul>
  );
}

function SpoolList({
  spools,
  integrations,
}: {
  spools: readonly FleetSpool[];
  integrations: readonly Integration[];
}) {
  const searchId = useId();
  const [search, setSearch] = useState("");
  const words = search.trim().toLowerCase().split(/\s+/).filter(Boolean);
  const shown = spools.filter((s) => {
    const text = haystack(s);
    return words.every((w) => text.includes(w));
  });
  if (spools.length === 0) {
    // No integration: Integrations already says so. None read: nothing could list a spool.
    if (integrations.length === 0) return null;
    return integrations.some((i) => i.status === "read") ? (
      <p>Spoolman lists no spools.</p>
    ) : (
      <p>No Spoolman integration was read, so no spools are listed.</p>
    );
  }
  return (
    <>
      <div className="pp-field pp-spool-search">
        <label htmlFor={searchId}>Search spools</label>
        <input
          id={searchId}
          type="search"
          value={search}
          placeholder="Name, material, location, lot or printer"
          onChange={(event) => setSearch(event.target.value)}
        />
      </div>
      <p role="status" className="pp-muted">
        {shown.length === spools.length
          ? `${spools.length} ${spools.length === 1 ? "spool" : "spools"}`
          : `${shown.length} of ${spools.length} spools match`}
      </p>
      <ul className="pp-spool-list">
        {shown.map((s) => (
          <SpoolRow key={s.spool_id} spool={s} />
        ))}
      </ul>
    </>
  );
}

/**
 * Fleet Spools (GRE-2233): every Spoolman spool, its grams left and the printer slots that
 * hold it, from `GET /api/v2/spools`. Each integration says whether it was read; a disabled
 * or unreachable one lists no spools, and an unknown weight reads "Not recorded".
 */
export function FleetSpoolsPanel() {
  const headingId = useId();
  const query = useQuery(spoolsQuery);
  const data = query.data;
  let body;
  if (data?.kind === "module_off") {
    body = (
      <ModuleOff
        module="Spoolman"
        where="this panel"
        wouldShow="every Spoolman spool, its grams left and the printer slot that holds it"
      />
    );
  } else if (data) {
    body = (
      <>
        <Integrations integrations={data.integrations} />
        <SpoolList spools={data.spools} integrations={data.integrations} />
      </>
    );
  } else if (query.isError) {
    body = (
      <div role="alert">
        <p>Could not read Spoolman spools: {query.error.message}.</p>
        <button type="button" className="pp-button" onClick={() => void query.refetch()}>
          Retry
        </button>
      </div>
    );
  } else {
    body = <p className="pp-muted">Reading Spoolman spools.</p>;
  }
  return (
    <section aria-labelledby={headingId} className="pp-fleet-spools">
      <h2 id={headingId}>Fleet Spools</h2>
      {data?.kind === "ready" && (
        <p className="pp-muted">
          <LoadedAt prefix="Read" at={query.dataUpdatedAt} />{" "}
          {query.isError && "Could not refresh; showing the last read."}
        </p>
      )}
      {body}
    </section>
  );
}
