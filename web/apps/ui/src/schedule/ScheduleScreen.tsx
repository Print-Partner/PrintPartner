import type { ScheduleView } from "@print-partner/rust-client";
import { useQuery } from "@tanstack/react-query";
import { useId, useRef, useState, type KeyboardEvent } from "react";
import { Link } from "react-router";
import { filled } from "../core/filament";
import { useModule } from "../core/modules";
import { useConnection } from "../frame/connection";
import { queryScreenState } from "../screen/queryState";
import { LoadedAt, ScreenTemplate, type ScreenState } from "../screen/ScreenTemplate";
import { PrinterStatus } from "../status/PrinterStatus";
import { useReducedMotion } from "../theme/useReducedMotion";
import { NOT_RECORDED } from "../screen/plate";
import "../screen/plate.css";
import {
  barWeight,
  blockKey,
  blockSummary,
  durationText,
  gramsText,
  filamentText,
  hasBlock,
  kindWords,
  partLines,
  partsText,
  scheduleQuery,
  swatchColor,
  when,
  type ScheduleBlock,
  type SchedulePrinter,
} from "./schedule";
import "./schedule.css";

function BuildCell({ block }: { block: ScheduleBlock }) {
  if (block.profile_id === null) return <>{NOT_RECORDED}</>;
  return (
    <Link to={`/builds/${block.profile_id}`} className="pp-link">
      {filled(block.build_name) ?? `Build ${block.profile_id}`}
    </Link>
  );
}

/** The expanded plate: the same facts and layout as a Beds plate on Today. */
function PlatePanel({
  id,
  labelledBy,
  block,
  kind,
  open,
}: {
  id: string;
  labelledBy: string;
  block: ScheduleBlock;
  /** The block's kind in words, from kindWords. */
  kind: string;
  open: boolean;
}) {
  const swatch = swatchColor(block.color_hex);
  return (
    <section
      id={id}
      role="region"
      aria-labelledby={labelledBy}
      className="pp-plate-panel pp-schedule-panel"
      hidden={!open}
    >
      <dl className="pp-plate-facts">
        <div>
          <dt>Build</dt>
          <dd>
            <BuildCell block={block} />
          </dd>
        </div>
        <div>
          <dt>Status</dt>
          <dd>{kind}</dd>
        </div>
        <div>
          <dt>File</dt>
          <dd className="pp-plate-file">{filled(block.filename) ?? NOT_RECORDED}</dd>
        </div>
        <div>
          <dt>Parts</dt>
          <dd>{partsText(block)}</dd>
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
            {filamentText(block)}
          </dd>
        </div>
        <div>
          <dt>Grams</dt>
          <dd>{gramsText(block)}</dd>
        </div>
        <div>
          <dt>Started</dt>
          <dd>{when(block.started_at)}</dd>
        </div>
        <div>
          <dt>Estimated end</dt>
          <dd>{when(block.estimated_end_at)}</dd>
        </div>
        <div>
          <dt>Duration</dt>
          <dd>{durationText(block.estimated_duration_seconds)}</dd>
        </div>
      </dl>
      {block.parts.length > 0 && (
        <ul aria-label={`Parts on plate ${block.ordinal + 1}`} className="pp-plate-parts">
          {partLines(block).map((line) => (
            <li key={line.id}>{line.text}</li>
          ))}
        </ul>
      )}
    </section>
  );
}

/**
 * One printer's timeline: its bars in order, then each bar's plate region under the row.
 * Esc anywhere in the row collapses its open plate and returns focus to that plate's bar.
 */
function PrinterRow({
  printer,
  openKey,
  onToggle,
}: {
  printer: SchedulePrinter;
  openKey: string | null;
  onToggle: (key: string, open: boolean) => void;
}) {
  const id = useId();
  const headingId = `${id}-heading`;
  const triggers = useRef(new Map<string, HTMLButtonElement>());
  const openHere = printer.blocks.find((b) => blockKey(printer, b) === openKey);

  const onRowKey = (event: KeyboardEvent<HTMLElement>) => {
    if (event.key !== "Escape" || !openHere) return;
    event.preventDefault();
    event.stopPropagation();
    const key = blockKey(printer, openHere);
    onToggle(key, false);
    triggers.current.get(key)?.focus({ preventScroll: true });
  };

  const onTriggerKey =
    (key: string, open: boolean) => (event: KeyboardEvent<HTMLButtonElement>) => {
      if (event.key !== "Enter" && event.key !== " ") return;
      event.preventDefault();
      event.stopPropagation();
      // A held key repeats keydown; only the first press toggles.
      if (!event.repeat) onToggle(key, !open);
    };

  return (
    <section className="pp-schedule-printer" aria-labelledby={headingId} onKeyDown={onRowKey}>
      <header className="pp-schedule-printer-head">
        <h2 id={headingId}>{printer.printer_name}</h2>
        <PrinterStatus state={printer.state.display} />
      </header>
      {printer.blocks.length === 0 ? (
        <p className="pp-muted">Nothing printing, on the bed or queued.</p>
      ) : (
        <>
          <ol className="pp-schedule-track" aria-label={`${printer.printer_name} timeline`}>
            {printer.blocks.map((block) => {
              const key = blockKey(printer, block);
              const open = key === openKey;
              const weight = barWeight(printer, block);
              return (
                <li
                  key={key}
                  className="pp-schedule-bar"
                  data-kind={block.kind}
                  data-open={open || undefined}
                  data-duration={weight === null ? "unknown" : undefined}
                  style={weight === null ? undefined : { flexGrow: weight }}
                >
                  <span className="pp-schedule-kind">{kindWords(printer, block)}</span>
                  <button
                    ref={(el) => {
                      if (el) triggers.current.set(key, el);
                      else triggers.current.delete(key);
                    }}
                    id={`${id}-${block.ordinal}-trigger`}
                    type="button"
                    className="pp-plate-trigger pp-schedule-trigger"
                    aria-expanded={open}
                    aria-controls={`${id}-${block.ordinal}-panel`}
                    onClick={() => onToggle(key, !open)}
                    onKeyDown={onTriggerKey(key, open)}
                  >
                    <span className="pp-plate-chevron" aria-hidden="true" />
                    <span className="pp-plate-summary">{blockSummary(printer, block)}</span>
                  </button>
                </li>
              );
            })}
          </ol>
          {printer.blocks.map((block) => (
            <PlatePanel
              key={blockKey(printer, block)}
              id={`${id}-${block.ordinal}-panel`}
              labelledBy={`${id}-${block.ordinal}-trigger`}
              block={block}
              kind={kindWords(printer, block)}
              open={blockKey(printer, block) === openKey}
            />
          ))}
        </>
      )}
    </section>
  );
}

function Timeline({ view }: { view: ScheduleView }) {
  const [openKey, setOpenKey] = useState<string | null>(null);
  // A refresh that drops the open block closes it, so a later block reusing its ID
  // (such as `active:{printer}`) does not open by itself.
  if (openKey !== null && !hasBlock(view, openKey)) setOpenKey(null);
  const reduced = useReducedMotion();
  // One plate open across the whole Schedule: opening one closes the last.
  const onToggle = (key: string, open: boolean) =>
    setOpenKey((current) => (open ? key : current === key ? null : current));
  return (
    <div className="pp-schedule" data-motion={reduced ? "reduced" : undefined}>
      <p className="pp-muted">
        <LoadedAt prefix="Read at" at={Date.parse(view.generated_at) || undefined} />
      </p>
      {view.printers.map((printer) => (
        <PrinterRow
          key={printer.printer_id}
          printer={printer}
          openKey={openKey}
          onToggle={onToggle}
        />
      ))}
    </div>
  );
}

/** Schedule: each printer's print or bed to clear, then its queued sends, as plate bars. */
export function ScheduleScreen() {
  const connection = useConnection();
  const farm = useModule("farm");
  const off = farm?.state === "off";
  // Read only once health says Farm is on, so a module that is off is never asked.
  const schedule = useQuery({ ...scheduleQuery, enabled: farm?.state === "on" });
  const state: ScreenState<ScheduleView> = off
    ? {
        kind: "module-off",
        module: "Farm",
        wouldShow: "each printer's print, bed to clear and queued sends",
      }
    : queryScreenState(schedule, connection, (view) => view.printers.length === 0);
  return (
    <ScreenTemplate
      title="Schedule"
      state={state}
      renderData={(view) => <Timeline view={view} />}
      empty={{
        message: "No printers yet. Printers you add in Settings appear here.",
        action: (
          <Link to="/settings#printers" className="pp-link">
            Add a printer in Settings
          </Link>
        ),
      }}
    />
  );
}
