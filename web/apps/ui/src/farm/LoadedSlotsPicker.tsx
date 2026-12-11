import type { FarmPrinterList, SetLoadedFilamentsRequest } from "@print-partner/rust-client";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useId, useState } from "react";
import { Link } from "react-router";
import { CoreError } from "../core/client";
import { readCore, writeCore } from "../core/rust";
import { spoolsQuery, type FleetSpool } from "../core/spools";
import { reason } from "../core/writes";
import { MutationButton } from "../screen/ScreenTemplate";
import { spoolTitle } from "./FleetSpoolsPanel";
import "./fleet-spools.css";

type LoadedFilament = FarmPrinterList["printers"][number]["loaded_filaments"][number];
type SlotRequest = SetLoadedFilamentsRequest["slots"][number];

/** A slot's choice: empty, keep its stored non-spool filament, or a spool reference. */
const EMPTY = "";
const KEEP = "keep";

/** `GET /api/v2/printers/{id}` for the printer's slot count. */
const printerQuery = (id: string) => ({
  queryKey: ["core", "printer", id],
  queryFn: ({ signal }: { signal: AbortSignal }) => readCore("readPrinter", { id }, signal),
});

const initialChoice = (slot: LoadedFilament | undefined) =>
  slot?.spool_id
    ? slot.spool_id
    : slot && (slot.filament_color_id || slot.label.trim())
      ? KEEP
      : EMPTY;

function spoolOption(spool: FleetSpool, printerId: string): string {
  const facts = [
    spoolTitle(spool),
    spool.material,
    spool.remaining_grams === null ? "grams not recorded" : `${spool.remaining_grams} g left`,
  ].filter(Boolean);
  const elsewhere = spool.loaded_on.filter((s) => s.printer_id !== printerId);
  const on = elsewhere.length
    ? ` (on ${elsewhere.map((s) => `${s.printer_name} slot ${s.slot}`).join(", ")})`
    : "";
  return `${facts.join(" · ")}${on}`;
}

/** The request row for one slot, or null when it is left empty. */
function slotRequest(
  slot: number,
  choice: string,
  stored: LoadedFilament | undefined,
  spools: ReadonlyMap<string, FleetSpool>,
): SlotRequest | null {
  if (choice === EMPTY) return null;
  if (choice === KEEP) {
    return {
      slot,
      filament_color_id: stored?.filament_color_id ?? null,
      label: stored?.label ?? null,
    };
  }
  const spool = spools.get(choice);
  // A stored spool the read does not list keeps its stored filament and label.
  if (!spool) {
    return {
      slot,
      spool_id: choice,
      filament_color_id: stored?.filament_color_id ?? null,
      label: stored?.label ?? null,
    };
  }
  return {
    slot,
    spool_id: spool.spool_id,
    filament_color_id: spool.filament_id,
    label: [spool.material, spool.name].filter(Boolean).join(" ") || null,
  };
}

/** What a refused save says: the core's detail and each refused field. */
function refusal(error: Error): { text: string; fields: string[] } {
  if (error instanceof CoreError && error.status === 404) {
    return { text: "This printer no longer exists, so nothing was saved.", fields: [] };
  }
  const fields =
    error instanceof CoreError ? error.errors.map((e) => `${e.pointer}: ${e.detail}`) : [];
  return { text: `Nothing was saved: ${reason(error)}`, fields };
}

/**
 * Which filament or Spoolman spool each slot holds (GRE-2233), written through
 * `PUT /api/v2/printers/{id}/loaded-filaments`. It records the slot only and contacts neither
 * Spoolman nor the printer. A refused save keeps the choices so they can be fixed and saved.
 */
export function LoadedSlotsPicker({
  printerId,
  loaded,
}: {
  printerId: string;
  loaded: readonly LoadedFilament[];
}) {
  const legendId = useId();
  const client = useQueryClient();
  const config = useQuery(printerQuery(printerId));
  const spoolRead = useQuery(spoolsQuery);
  const spools = spoolRead.data?.kind === "ready" ? spoolRead.data.spools : [];
  const byId = new Map(spools.map((s) => [s.spool_id, s]));
  const stored = new Map(loaded.map((s) => [s.slot, s]));
  const [choices, setChoices] = useState<Record<number, string>>({});
  const choiceOf = (slot: number) => choices[slot] ?? initialChoice(stored.get(slot));
  const save = useMutation({
    mutationFn: (slots: SlotRequest[]) =>
      writeCore("setPrinterLoadedFilaments", { id: printerId }, { slots }),
    retry: false,
    onSuccess: () =>
      Promise.all([
        client.invalidateQueries({ queryKey: ["core", "printers"] }),
        client.invalidateQueries({ queryKey: spoolsQuery.queryKey }),
      ]),
  });

  if (!config.data) {
    return config.isError ? (
      <p role="alert">
        Could not read this printer's slots: {config.error.message}.{" "}
        <button type="button" className="pp-button" onClick={() => void config.refetch()}>
          Retry
        </button>
      </p>
    ) : (
      <p className="pp-muted">Reading this printer's filament slots.</p>
    );
  }
  const count = config.data.max_filament_slots;
  if (count === 0) {
    return (
      <p>
        This printer has no filament slots.{" "}
        <Link to="/settings#printers" className="pp-link">
          Set its slot count in Settings
        </Link>
      </p>
    );
  }
  const slots = Array.from({ length: count }, (_, i) => i + 1);
  const submit = () => {
    if (save.isPending) return;
    const body = slots.flatMap(
      (slot) => slotRequest(slot, choiceOf(slot), stored.get(slot), byId) ?? [],
    );
    save.mutate(body);
  };
  const failure = save.isError ? refusal(save.error) : null;
  return (
    <fieldset className="pp-slot-picker" aria-describedby={`${legendId}-note`}>
      <legend id={legendId}>Loaded filament</legend>
      <p id={`${legendId}-note`} className="pp-muted">
        {spoolRead.data?.kind === "module_off"
          ? "The Spoolman module is off, so only stored filaments can be kept or cleared."
          : spoolRead.isError
            ? `Spoolman spools could not be read: ${spoolRead.error.message}.`
            : "Saving records each slot only; it does not contact Spoolman or the printer."}
      </p>
      {slots.map((slot) => (
        <SlotSelect
          key={slot}
          slot={slot}
          value={choiceOf(slot)}
          stored={stored.get(slot)}
          spools={spools}
          printerId={printerId}
          onChange={(value) => {
            save.reset();
            setChoices((c) => ({ ...c, [slot]: value }));
          }}
        />
      ))}
      <div className="pp-dialog-actions">
        <MutationButton onClick={submit}>{save.isPending ? "Saving" : "Save slots"}</MutationButton>
      </div>
      <div role="status">{save.isSuccess && <p>Saved the loaded filament.</p>}</div>
      {failure && (
        <div role="alert">
          <p>{failure.text}</p>
          {failure.fields.length > 0 && (
            <ul className="pp-slot-picker-errors">
              {failure.fields.map((f) => (
                <li key={f}>{f}</li>
              ))}
            </ul>
          )}
        </div>
      )}
    </fieldset>
  );
}

function SlotSelect({
  slot,
  value,
  stored,
  spools,
  printerId,
  onChange,
}: {
  slot: number;
  value: string;
  stored: LoadedFilament | undefined;
  spools: readonly FleetSpool[];
  printerId: string;
  onChange: (value: string) => void;
}) {
  const id = useId();
  const storedSpool = stored?.spool_id;
  const unlisted = storedSpool && !spools.some((s) => s.spool_id === storedSpool);
  const keep = Boolean(stored && (stored.filament_color_id || stored.label.trim()) && !storedSpool);
  return (
    <div className="pp-field">
      <label htmlFor={id}>Slot {slot}</label>
      <select id={id} value={value} onChange={(event) => onChange(event.target.value)}>
        <option value={EMPTY}>Empty</option>
        {keep && (
          <option
            value={KEEP}
          >{`Keep ${stored?.label.trim() || stored?.filament_color_id}`}</option>
        )}
        {unlisted && (
          <option
            value={storedSpool}
          >{`Stored spool ${storedSpool} (not read from Spoolman)`}</option>
        )}
        {spools.map((s) => (
          <option key={s.spool_id} value={s.spool_id}>
            {spoolOption(s, printerId)}
          </option>
        ))}
      </select>
    </div>
  );
}
