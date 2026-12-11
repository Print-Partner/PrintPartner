import { useQuery } from "@tanstack/react-query";
import { useId, useRef, type KeyboardEvent } from "react";
import { Link } from "react-router";
import { filled } from "../core/filament";
import { buildsQuery } from "../core/builds";
import { listWords, partName, plural, type Bed } from "./beds";
import "./beds-expand.css";

/** Shown for every detail the core does not store for a printed plate yet. */
export const NOT_RECORDED = "Not recorded";

const when = (at: string | null | undefined) =>
  at
    ? new Date(at).toLocaleString("en-US", { dateStyle: "medium", timeStyle: "short" })
    : NOT_RECORDED;

/** Share of this result's units already confirmed or rejected, as a whole percent. */
const resolvedPercent = (bed: Bed) =>
  bed.result.unit_count === 0
    ? 0
    : Math.round((bed.result.resolved_unit_count / bed.result.unit_count) * 100);

/** One line per Part on the plate: its file name and the unit numbers printed there. */
function partLines(bed: Bed) {
  const parts = new Map<number, { name: string; numbers: number[] }>();
  for (const unit of bed.result.units) {
    const part = parts.get(unit.part_id) ?? { name: partName(unit), numbers: [] };
    part.numbers.push(unit.unit_index + 1);
    parts.set(unit.part_id, part);
  }
  return [...parts.entries()].map(([id, { name, numbers }]) => ({
    id,
    text: `${name}: ${numbers.length === 1 ? "unit" : "units"} ${listWords(numbers.map(String))}`,
  }));
}

/**
 * The trigger's text and accessible name: "Plate N · % · printer · start to end". Start is
 * recorded once the watcher saw the print running; before that it reads "Not recorded".
 */
const plateSummary = (bed: Bed, ordinal: number) => [
  `Plate ${ordinal}`,
  `${resolvedPercent(bed)}% confirmed`,
  bed.printer,
  `${when(bed.result.started_at)} to ${when(bed.result.completed_at)}`,
];

/** The units' shared filament: its catalog label, material and color, as far as recorded. */
function filamentText(result: Bed["result"]): string {
  const facts = [result.filament_label, result.material, result.color_hex]
    .map(filled)
    .filter((f) => f !== null);
  return facts.length > 0 ? facts.join(" · ") : NOT_RECORDED;
}

/** The plate's grams and whether a print measured them or the slicer estimated them. */
const gramsText = (result: Bed["result"]) =>
  result.grams == null
    ? NOT_RECORDED
    : `${result.grams} g${result.grams_basis ? ` (${result.grams_basis})` : ""}`;

/**
 * One bed's plate as a disclosure: a trigger bar that expands the stored plan and plate
 * details in place inside the bed card. Esc collapses it and returns focus to the trigger.
 */
export function BedPlateDetail({
  bed,
  ordinal,
  open,
  onToggle,
}: {
  bed: Bed;
  /** The plate's place among the beds Today lists, from 1. */
  ordinal: number;
  open: boolean;
  onToggle: (open: boolean) => void;
}) {
  const id = useId();
  const triggerId = `${id}-trigger`;
  const panelId = `${id}-panel`;
  const trigger = useRef<HTMLButtonElement>(null);
  const builds = useQuery(buildsQuery);
  const buildId = bed.result.profile_id;
  const build = builds.data?.profiles.find((p) => p.id === buildId);

  const onTriggerKey = (event: KeyboardEvent<HTMLButtonElement>) => {
    if (event.key !== "Enter" && event.key !== " ") return;
    event.preventDefault();
    event.stopPropagation();
    // A held key repeats keydown; only the first press toggles.
    if (!event.repeat) onToggle(!open);
  };
  const onPanelKey = (event: KeyboardEvent<HTMLElement>) => {
    if (event.key !== "Escape" || !open) return;
    event.preventDefault();
    event.stopPropagation();
    onToggle(false);
    trigger.current?.focus();
  };

  const parts = new Set(bed.result.units.map((u) => u.part_id)).size;
  const swatch = filled(bed.result.color_hex);
  const buildCell = build ? (
    <Link to={`/builds/${build.id}`} className="pp-link">
      {build.name}
    </Link>
  ) : builds.isPending ? (
    "Loading…"
  ) : (
    `Build ${buildId}`
  );

  return (
    <div className="pp-plate" data-open={open || undefined} onKeyDown={onPanelKey}>
      <button
        ref={trigger}
        id={triggerId}
        type="button"
        className="pp-plate-trigger"
        aria-expanded={open}
        aria-controls={panelId}
        onClick={() => onToggle(!open)}
        onKeyDown={onTriggerKey}
      >
        <span className="pp-plate-chevron" aria-hidden="true" />
        <span className="pp-plate-summary">{plateSummary(bed, ordinal).join(" · ")}</span>
      </button>
      <section
        id={panelId}
        role="region"
        aria-labelledby={triggerId}
        className="pp-plate-panel"
        hidden={!open}
      >
        <dl className="pp-plate-facts">
          <div>
            <dt>Build</dt>
            <dd>{buildCell}</dd>
          </div>
          <div>
            <dt>File</dt>
            <dd className="pp-plate-file">{bed.result.filename}</dd>
          </div>
          <div>
            <dt>Parts</dt>
            <dd>{plural(parts, "part")}</dd>
          </div>
          <div>
            <dt>Units</dt>
            <dd>{`${bed.result.resolved_unit_count} of ${plural(bed.result.unit_count, "unit")} confirmed or rejected`}</dd>
          </div>
          <div>
            <dt>Filament</dt>
            <dd>
              {swatch && (
                <span
                  className="pp-filament-swatch pp-plate-swatch"
                  aria-hidden="true"
                  style={{ background: swatch }}
                />
              )}
              {filamentText(bed.result)}
            </dd>
          </div>
          <div>
            <dt>Grams</dt>
            <dd>{gramsText(bed.result)}</dd>
          </div>
          <div>
            <dt>Started</dt>
            <dd>{when(bed.result.started_at)}</dd>
          </div>
          <div>
            <dt>Ended</dt>
            <dd>{when(bed.result.completed_at)}</dd>
          </div>
        </dl>
        <ul aria-label={`Parts on plate ${ordinal}`} className="pp-plate-parts">
          {partLines(bed).map((line) => (
            <li key={line.id}>{line.text}</li>
          ))}
        </ul>
        {bed.pending.length > 0 && (
          <p className="pp-muted">
            {`Waiting to confirm: ${bed.pending.map((u) => `${partName(u)} unit ${u.unit_index + 1}`).join(", ")}.`}
          </p>
        )}
      </section>
    </div>
  );
}
