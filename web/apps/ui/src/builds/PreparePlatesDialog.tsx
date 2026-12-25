import { useEffect, useId, useRef, useState } from "react";
import { Dialog } from "../frame/Dialog";
import { MutationButton } from "../screen/ScreenTemplate";
import { plural } from "../screen/plate";
import { choiceKey, type PlatePrinter, type SetupPlateWorkspace } from "./managedPlates";
import {
  changeText,
  countUnits,
  partsToPrint,
  pickUnits,
  unitNumbers,
  type PartUnits,
} from "./plateUnits";

/** Parts shown before "Show more". Choosing for all of them covers the ones not shown too. */
const PAGE = 50;
/** A list this long gets a filter. */
const FILTER_FROM = 8;

const OFF = "Not on a Plate";
const MIXED = "mixed";

const nameAndModel = ({ name, model }: PlatePrinter) =>
  name === model ? name : `${name} (${model})`;
const bedSize = ({ bed_width_um, bed_depth_um, bed_height_um }: PlatePrinter) =>
  `${[bed_width_um, bed_depth_um, bed_height_um].map((um) => um / 1000).join(" × ")} mm bed`;

/** Tells `printer` from the others: printers can share a name and model, and then a bed size too. */
function printerLabel(printer: PlatePrinter, printers: readonly PlatePrinter[]): string {
  const alike = printers.filter((other) => nameAndModel(other) === nameAndModel(printer));
  if (alike.length < 2) return nameAndModel(printer);
  const sameBed = alike.filter((other) => bedSize(other) === bedSize(printer));
  const id = sameBed.length > 1 ? `, ID ${printer.id}` : "";
  return `${nameAndModel(printer)}, ${bedSize(printer)}${id}`;
}

function PrinterSelect({
  id,
  label,
  value,
  printers,
  onChange,
}: {
  id?: string;
  label?: string;
  /** A printer's id, "" for not on a Plate, or MIXED. */
  value: string;
  printers: readonly PlatePrinter[];
  onChange: (printer: string) => void;
}) {
  return (
    <select
      id={id}
      aria-label={label}
      value={value}
      onChange={(event) => onChange(event.currentTarget.value)}
    >
      {value === MIXED && (
        <option value={MIXED} disabled>
          Different choices
        </option>
      )}
      <option value="">{OFF}</option>
      {printers.map((printer) => (
        <option key={printer.id} value={printer.id}>
          {printerLabel(printer, printers)}
        </option>
      ))}
    </select>
  );
}

type Choice = {
  printers: readonly PlatePrinter[];
  /** The printer a unit goes to, or "" for none. */
  printerOf: (token: string) => string;
  choose: (parts: readonly PartUnits[], printer: string) => void;
};

/** The one printer all these units go to, "" when none has one, or MIXED. */
function sharedPrinter(parts: readonly PartUnits[], printerOf: Choice["printerOf"]): string {
  const chosen = new Set(parts.flatMap(({ units }) => units.map(({ token }) => printerOf(token))));
  const [only = ""] = chosen;
  return chosen.size > 1 ? MIXED : only;
}

function PartRow({ part, choice }: { part: PartUnits; choice: Choice }) {
  const [split, setSplit] = useState(false);
  const { printers, printerOf, choose } = choice;
  const what = unitNumbers(part.units.map(({ number }) => number));
  return (
    <li>
      <div className="pp-plate-choice">
        <div>
          <strong>{part.filename}</strong>
          <span className="pp-fact-detail">
            {what} of {part.required}
            {part.detail && ` · ${part.detail}`}
          </span>
        </div>
        <PrinterSelect
          label={`Printer for ${part.filename} ${what}`}
          value={sharedPrinter([part], printerOf)}
          printers={printers}
          onChange={(printer) => choose([part], printer)}
        />
        {part.units.length > 1 && (
          <button
            type="button"
            className="pp-button"
            aria-expanded={split}
            aria-label={`Choose for each unit of ${part.filename}`}
            onClick={() => setSplit(!split)}
          >
            Each unit
          </button>
        )}
      </div>
      {split && (
        <ul className="pp-plate-choices" aria-label={`Units of ${part.filename}`}>
          {part.units.map((unit) => (
            <li key={unit.token} className="pp-plate-choice">
              <span>Unit {unit.number}</span>
              <PrinterSelect
                label={`Printer for ${part.filename} unit ${unit.number}`}
                value={printerOf(unit.token)}
                printers={printers}
                onChange={(printer) => choose([{ ...part, units: [unit] }], printer)}
              />
            </li>
          ))}
        </ul>
      )}
    </li>
  );
}

function ChoosePrinters({ parts, choice }: { parts: readonly PartUnits[]; choice: Choice }) {
  const ids = useId();
  const [filter, setFilter] = useState("");
  const [limit, setLimit] = useState(PAGE);
  const words = filter.trim().toLowerCase();
  const shown = parts.filter((part) =>
    `${part.filename} ${part.detail}`.toLowerCase().includes(words),
  );
  return (
    <>
      <div className="pp-fields pp-plate-choose-all">
        {parts.length >= FILTER_FROM && (
          <div className="pp-field">
            <label htmlFor={`${ids}-filter`}>Filter by Part, Source folder or role</label>
            <input
              id={`${ids}-filter`}
              type="search"
              value={filter}
              autoComplete="off"
              onChange={(event) => {
                setFilter(event.target.value);
                setLimit(PAGE);
              }}
            />
          </div>
        )}
        {shown.length > 0 && (
          <div className="pp-field">
            <label htmlFor={`${ids}-all`}>
              Printer for {words ? "the" : "all"} {plural(countUnits(shown), "unit")}
              {words && " that match"}
            </label>
            <PrinterSelect
              id={`${ids}-all`}
              value={sharedPrinter(shown, choice.printerOf)}
              printers={choice.printers}
              onChange={(printer) => choice.choose(shown, printer)}
            />
          </div>
        )}
      </div>
      <p className="pp-muted">
        Only printers with a bed width, depth and height in Settings are listed.
      </p>
      {shown.length === 0 && (
        <p className="pp-muted">
          {parts.length === 0 ? "Every unit is printed." : "No Part matches this filter."}
        </p>
      )}
      <ul className="pp-plate-choices" aria-label="Parts to print">
        {shown.slice(0, limit).map((part) => (
          <PartRow key={part.id} part={part} choice={choice} />
        ))}
      </ul>
      {shown.length > limit && (
        <button type="button" className="pp-button" onClick={() => setLimit(limit + PAGE)}>
          Show {Math.min(PAGE, shown.length - limit)} more of {shown.length} Parts
        </button>
      )}
    </>
  );
}

function UnitList({ title, parts }: { title: string; parts: readonly PartUnits[] }) {
  const id = useId();
  if (parts.length === 0) return null;
  return (
    <>
      <h3 id={id}>
        {title}: {plural(countUnits(parts), "unit")}
      </h3>
      <ul aria-labelledby={id} className="pp-plate-review">
        {parts.map((part) => (
          <li key={part.id}>
            {part.filename} {unitNumbers(part.units.map(({ number }) => number))} of {part.required}
            {part.detail && <span className="pp-fact-detail">{part.detail}</span>}
          </li>
        ))}
      </ul>
    </>
  );
}

function Review({ parts, choice }: { parts: readonly PartUnits[]; choice: Choice }) {
  const off = pickUnits(parts, (token) => choice.printerOf(token) === "");
  return (
    <>
      {choice.printers.map((printer) => (
        <UnitList
          key={printer.id}
          title={printerLabel(printer, choice.printers)}
          parts={pickUnits(parts, (token) => choice.printerOf(token) === printer.id)}
        />
      ))}
      <UnitList title={OFF} parts={off} />
      {off.length > 0 && (
        <p className="pp-muted">
          Units left off cannot be added to these Plates here. The STL pack still has them, and you
          can still tick them on Checkoff.
        </p>
      )}
      <p className="pp-muted">
        Print Partner arranges the units on as many Plates as they need. Nothing is sliced, queued
        or sent to a printer.
      </p>
    </>
  );
}

/**
 * Chooses printers for the units still to print, shows the choice, and hands it to `onPrepare`
 * only from the second step's button. Closing it stores nothing. When a newer read changes the
 * Plan, its units or the printers, it says what changed and goes back to the first step.
 */
export function PreparePlatesDialog({
  workspace,
  pending,
  problem,
  onEdit,
  onPrepare,
  onClose,
}: {
  workspace: SetupPlateWorkspace;
  pending: boolean;
  /** Why the last try did not prepare Plates. */
  problem: string | null;
  /** The choice changed, so `problem` is about an earlier one. */
  onEdit: () => void;
  onPrepare: (workspace: SetupPlateWorkspace, printerOf: ReadonlyMap<string, string>) => void;
  onClose: () => void;
}) {
  const [shown, setShown] = useState(workspace);
  const [changed, setChanged] = useState<string | null>(null);
  const [review, setReview] = useState(false);
  const [chosen, setChosen] = useState<ReadonlyMap<string, string>>(new Map());
  const [refused, setRefused] = useState<string | null>(null);
  const step = useRef<HTMLParagraphElement>(null);

  if (workspace !== shown && !pending) {
    setShown(workspace);
    if (choiceKey(workspace) !== choiceKey(shown)) {
      setChanged(changeText(shown, workspace));
      setReview(false);
    }
  }
  // A refusal is about a choice, so the choice is what the user sees next.
  if (problem !== refused) {
    setRefused(problem);
    if (problem !== null) setReview(false);
  }
  // The button that was pressed is gone after a step, and its focus with it.
  const firstStep = useRef(true);
  useEffect(() => {
    if (!firstStep.current) step.current?.focus();
    firstStep.current = false;
  }, [review]);

  const { printers } = shown;
  const parts = partsToPrint(shown.units);
  const total = countUnits(parts);
  const printed = shown.units.length - total;
  const only = printers.length === 1 ? (printers[0]?.id ?? "") : "";
  const printerOf = (token: string) => {
    const printer = chosen.get(token) ?? only;
    return printers.some(({ id }) => id === printer) ? printer : "";
  };
  const choice: Choice = {
    printers,
    printerOf,
    choose: (which, printer) => {
      const next = new Map(chosen);
      for (const { units } of which) for (const { token } of units) next.set(token, printer);
      setChosen(next);
      setChanged(null);
      onEdit();
    },
  };
  const placed = new Map(
    parts
      .flatMap(({ units }) => units.map(({ token }) => [token, printerOf(token)] as const))
      .filter(([, printer]) => printer !== ""),
  );
  const off = pending
    ? "Preparing Plates."
    : placed.size === 0
      ? "Choose a printer for at least one unit."
      : null;

  return (
    <Dialog title="Prepare Plates" onClose={onClose}>
      <p ref={step} tabIndex={-1}>
        {review
          ? `Check the ${plural(placed.size, "unit")} to lay out.`
          : `${plural(total, "unit")} left to print.${printed > 0 ? ` Already printed, and not laid out again: ${printed} of ${shown.units.length}.` : ""}`}
      </p>
      {/* Mounted while empty, so a screen reader announces what appears in it. */}
      <div role="status">
        {[problem, changed].map(
          (text) =>
            text && (
              <div key={text} className="pp-banner" data-kind="attention">
                <p>{text}</p>
              </div>
            ),
        )}
      </div>
      {review ? (
        <Review parts={parts} choice={choice} />
      ) : (
        <ChoosePrinters parts={parts} choice={choice} />
      )}
      <div className="pp-dialog-actions pp-plate-actions">
        <button type="button" className="pp-button" onClick={onClose}>
          {pending ? "Close" : "Cancel"}
        </button>
        {review && !pending && (
          <button type="button" className="pp-button" onClick={() => setReview(false)}>
            Back
          </button>
        )}
        {review ? (
          <MutationButton key="prepare" primary off={off} onClick={() => onPrepare(shown, placed)}>
            Prepare Plates
          </MutationButton>
        ) : (
          <MutationButton
            key="review"
            primary
            off={off}
            onClick={() => {
              setChanged(null);
              onEdit();
              setReview(true);
            }}
          >
            Review
          </MutationButton>
        )}
      </div>
    </Dialog>
  );
}
