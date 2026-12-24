import type { BulkMoveReceipt, PrinterConfig } from "@print-partner/rust-client";
import { useQueries, useQuery } from "@tanstack/react-query";
import { useId } from "react";
import { CoreError } from "../core/client";
import { filled } from "../core/filament";
import { writeCore } from "../core/rust";
import type { QueuedSend } from "../core/sendQueue";
import { scheduleQuery } from "../core/schedule";
import { useSpoolJoin } from "../core/spools";
import { reason, resendable } from "../core/writes";
import { Dialog } from "../frame/Dialog";
import { OFFLINE_REASON, useConnection } from "../frame/connection";
import { noAnswer, useQueueChange, useRecordUndo } from "../screen/queueUndo";
import {
  moveSummary,
  plates,
  printerConfigQuery,
  printersQuery,
  verdictFor,
  verdictWords,
  type Verdict,
} from "./queueMove";

type Pick = { target: { id: string; name: string }; verdict: Verdict };

const isConflict = (error: Error) => error instanceof CoreError && error.code === "version_changed";

const moveProblem = (error: Error) =>
  resendable(error)
    ? noAnswer("the plates may have moved", error)
    : `Nothing moved: ${reason(error)}`;

/**
 * Picks the printer the selected queued plates move to. Every printer stays listed and
 * focusable; one that cannot take any selected plate says why and does nothing when chosen.
 * The move sends the queue version the plates were read at, so a changed queue moves nothing.
 */
export function MoveToPrinter({
  items,
  version,
  onClose,
  onConflict,
  onMoved,
}: {
  items: readonly QueuedSend[];
  version: number;
  onClose: () => void;
  onConflict: () => void;
  /** Runs once the queue has been read again. */
  onMoved: (summary: string) => void;
}) {
  const recordUndo = useRecordUndo();
  const offline = useConnection() === "offline";
  const baseId = useId();
  const printers = useQuery({ ...printersQuery, select: useSpoolJoin(true) });
  const list = printers.data?.printers ?? [];
  const configs = useQueries({ queries: list.map((p) => printerConfigQuery(p.id)) });
  const schedule = useQuery(scheduleQuery);
  const checking = printers.isPending || schedule.isPending || configs.some((c) => c.isPending);

  const configById = new Map<string, PrinterConfig>();
  configs.forEach((c) => c.data && configById.set(c.data.id, c.data));
  // A queued plate's filament, when its Build recorded one; never guessed from a name.
  const filamentOf = new Map<string, string>();
  for (const printer of schedule.data?.printers ?? []) {
    for (const block of printer.blocks) {
      const filament = filled(block.filament_color_id);
      if (block.kind === "queued" && filament) filamentOf.set(block.id, filament);
    }
  }

  const move = useQueueChange({
    name: "move",
    send: ({ target, verdict }: Pick): Promise<BulkMoveReceipt> =>
      writeCore(
        "moveQueuedSends",
        {},
        {
          expected_version: version,
          item_ids: verdict.movable,
          target_printer_id: target.id,
        },
      ),
    onAnswer: (receipt, { target, verdict }, reread) => {
      const summary = moveSummary(receipt, verdict.held, target.name);
      recordUndo("move", receipt, summary.replace(/\.$/, ""));
      void reread.then(() => onMoved(summary));
    },
    onFail: (error) => {
      if (isConflict(error)) onConflict();
    },
  });

  const title = `Move ${plates(items.length)} to a printer`;
  return (
    <Dialog title={title} onClose={onClose} className="pp-queue-picker">
      {checking ? (
        <p role="status">Checking each printer’s profile and loaded filament…</p>
      ) : printers.isError ? (
        <p role="alert">Could not read the printers: {reason(printers.error)}</p>
      ) : (
        <ul className="pp-queue-targets" aria-label="Target printers">
          {list.map((printer, i) => {
            const verdict = verdictFor(items, printer, configById, filamentOf);
            const why = offline
              ? OFFLINE_REASON
              : verdict.movable.length === 0
                ? verdictWords(verdict, items.length)
                : null;
            const note = why ?? verdictWords(verdict, items.length);
            const noteId = `${baseId}-${i}`;
            const off = Boolean(why) || move.pending;
            return (
              <li key={printer.id}>
                <button
                  type="button"
                  className="pp-button pp-queue-target"
                  aria-disabled={off || undefined}
                  aria-describedby={note ? noteId : undefined}
                  onClick={off ? undefined : () => move.change({ target: printer, verdict })}
                >
                  {printer.name}
                </button>
                {note && (
                  <span
                    id={noteId}
                    className="pp-queue-target-note"
                    data-blocked={why ? "" : undefined}
                  >
                    {note}
                  </span>
                )}
              </li>
            );
          })}
        </ul>
      )}
      {move.error && !isConflict(move.error) && <p role="alert">{moveProblem(move.error)}</p>}
      <p className="pp-queue-picker-hint">
        A plate moves only to a printer with the same model, bed size and slicer preset. The core
        checks the preset when the plates move.
      </p>
      <div className="pp-dialog-actions">
        <button type="button" className="pp-button" onClick={onClose}>
          Cancel
        </button>
      </div>
    </Dialog>
  );
}
