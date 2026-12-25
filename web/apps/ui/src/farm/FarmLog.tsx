import type { FarmLogPage } from "@print-partner/rust-client";
import { useInfiniteQuery, useQuery, useQueryClient } from "@tanstack/react-query";
import { useEffect, useRef, type RefObject } from "react";
import { Link } from "react-router";
import { CoreError } from "../core/client";
import { useModule } from "../core/modules";
import { readCore, writeCore } from "../core/rust";
import { useConnection } from "../frame/connection";
import { UndoOutcome, useBurstUndo } from "../screen/BurstUndo";
import { OlderEntries, usePagedScreenState } from "../screen/OlderEntries";
import { spendUndo } from "../screen/queueUndo";
import { MutationButton, ScreenTemplate, type ScreenState } from "../screen/ScreenTemplate";
import { dateText } from "../builds/format";
import { FarmDeductions } from "./FarmDeductions";
import { printersQuery } from "./queueMove";

type Entry = FarmLogPage["entries"][number];
type UndoReason = NonNullable<Entry["undo"]["reason"]>;

const KIND_WORDS: Record<Entry["kind"], string> = {
  checkoff_burst: "Checkoff burst",
  checkoff_burst_undo: "Undo of a checkoff burst",
  send: "Send",
  printer_cancel: "Printer cancel",
  queue_move: "Queue move",
  queue_reorder: "Queue reorder",
  queue_requeue: "Re-queue",
  queue_reflow: "Reflow",
  queue_undo: "Undo of a queue change",
};

/** The refusals after which a queue change can never be undone. */
const SPENT = new Set(["already_undone", "version_changed"]);

/** Why an entry cannot be undone, as docs/farm-log.md lists them. */
const UNDO_REASONS: Record<UndoReason, string> = {
  already_undone: "Already undone",
  receipt_expired: "Too old: its record was dropped",
  state_changed: "Checkoff changed since",
  queue_changed: "The send queue changed since",
  archived: "A Build it touched is archived",
  printer_command: "A printer command cannot be undone",
  undo_entry: "An undo cannot be undone",
};

/**
 * `GET /api/v2/farm-log`, newest first, one page at a time. Older pages load from the
 * previous page's `next_cursor`.
 */
const farmLogQuery = {
  queryKey: ["core", "farm-log"],
  queryFn: ({ pageParam, signal }: { pageParam: string | null; signal: AbortSignal }) =>
    readCore("listFarmLog", {}, signal, pageParam ? { cursor: pageParam } : undefined, {
      rejectRedirect: true,
    }),
  initialPageParam: null as string | null,
  getNextPageParam: (page: FarmLogPage) => page.next_cursor,
};

function UndoCell({ entry, onUndo }: { entry: Entry; onUndo: (entry: Entry) => void }) {
  const { undo } = entry;
  if (undo.undoable) return <MutationButton onClick={() => onUndo(entry)}>Undo</MutationButton>;
  return (
    <>
      Not undoable
      {undo.reason && <span className="pp-fact-detail">{UNDO_REASONS[undo.reason]}</span>}
      {undo.reason === "state_changed" && undo.detail && (
        <span className="pp-fact-detail">{undo.detail}</span>
      )}
    </>
  );
}

function LogTable({
  entries,
  onUndo,
  table,
}: {
  entries: Entry[];
  onUndo: (entry: Entry) => void;
  table: RefObject<HTMLTableElement | null>;
}) {
  const printers = useQuery(printersQuery).data?.printers;
  // A printer no longer configured shows its id.
  const name = (id: string) => printers?.find((printer) => printer.id === id)?.name ?? id;
  return (
    <table ref={table} className="pp-farm-table" aria-label="Farm log">
      <thead>
        <tr>
          <th scope="col">When</th>
          <th scope="col">Action</th>
          <th scope="col">Builds</th>
          <th scope="col">Printers</th>
          <th scope="col">Undo</th>
        </tr>
      </thead>
      <tbody>
        {entries.map((entry) => (
          <tr key={entry.id} data-entry={entry.id} tabIndex={-1}>
            <td data-label="When">{dateText(entry.at)}</td>
            <th scope="row">
              {KIND_WORDS[entry.kind]}
              <span className="pp-fact-detail">{entry.summary}</span>
            </th>
            <td data-label={entry.build_ids.length > 0 ? "Builds" : undefined}>
              {entry.build_ids.map((build, index) => (
                <span key={build}>
                  {index > 0 && ", "}
                  <Link to={`/builds/${build}/history`} className="pp-link num">
                    Build {build}
                  </Link>
                </span>
              ))}
            </td>
            <td data-label={entry.printer_ids.length > 0 ? "Printers" : undefined}>
              {entry.printer_ids.map(name).join(", ")}
            </td>
            <td>
              <UndoCell entry={entry} onUndo={onUndo} />
            </td>
          </tr>
        ))}
      </tbody>
    </table>
  );
}

/**
 * The farm log: the Filament deductions list, then printer and queue actions across the
 * fleet, newest first, with Undo on each entry the core says it can undo now. Sends never
 * offer Undo.
 */
export function FarmLog() {
  const connection = useConnection();
  const farm = useModule("farm");
  const client = useQueryClient();
  const query = useInfiniteQuery({
    ...farmLogQuery,
    // Not read until /health says the Farm module is on or degraded, so an off module is
    // never asked.
    enabled: farm !== undefined && farm.state !== "off",
  });
  // Each read tells which queue changes can no longer be undone, even when the answer to the
  // undo or to a later change was lost. The queue's version only rises, so that is final.
  const pages = query.data?.pages;
  useEffect(() => {
    const entries = pages?.flatMap((page) => page.entries) ?? [];
    spendUndo(
      client,
      entries.flatMap((entry) =>
        entry.undo_token && !entry.undo.undoable ? [entry.undo_token] : [],
      ),
    );
  }, [client, pages]);
  const table = useRef<HTMLTableElement>(null);
  const { undo, start, message } = useBurstUndo(
    async (entry: Entry) => {
      // Farm and Today may hold the Undo step of this very change, so they stop offering it.
      const spend = () => entry.undo_token && spendUndo(client, [entry.undo_token]);
      try {
        const undone = await writeCore("undoFarmLogEntry", { id: entry.id });
        spend();
        return undone;
      } catch (error) {
        if (error instanceof CoreError && SPENT.has(error.code ?? "")) spend();
        throw error;
      }
    },
    // An undo refreshes the Farm log, every Build's History and the send queue. Checkoff
    // progress reloads when that screen is opened again.
    () =>
      Promise.all([
        client.invalidateQueries({ queryKey: farmLogQuery.queryKey }),
        client.invalidateQueries({ queryKey: ["core", "history"] }),
        client.invalidateQueries({ queryKey: ["core", "send-queue"] }),
        client.invalidateQueries({ queryKey: ["core", "schedule"] }),
      ]),
    // The queue's refusal after a lost undo, as "already undone" is a burst's.
    (error) => error.code === "already_undone",
  );
  const log = usePagedScreenState(query, connection, (data) => data.pages[0]?.entries.length === 0);
  const state: ScreenState<{ pages: FarmLogPage[] }> =
    farm?.state === "off" ? { kind: "module-off", module: "Farm", wouldShow: "the farm log" } : log;
  const what = undo.variables && KIND_WORDS[undo.variables.kind].toLowerCase();
  return (
    <ScreenTemplate
      title="Farm log"
      state={state}
      // The deduction list stands apart from the log's own state: a deduction can outlive
      // the log entry of the burst that recorded it.
      subnav={
        farm !== undefined &&
        farm.state !== "off" && (
          <>
            <FarmDeductions />
            <h2>Actions</h2>
          </>
        )
      }
      renderData={(data) => (
        <>
          <UndoOutcome
            undo={undo}
            message={message}
            what={what}
            done={undo.data?.summary ?? `Undid the ${what}.`}
            reloaded="The log"
          />
          <LogTable
            entries={data.pages.flatMap((page) => page.entries)}
            onUndo={start}
            table={table}
          />
          <OlderEntries query={query} queryKey={farmLogQuery.queryKey} table={table} />
        </>
      )}
      empty={{
        message: "No farm actions yet. Checkoff bursts, sends and queue changes appear here.",
        action: (
          <Link to="/farm" className="pp-link">
            View Farm
          </Link>
        ),
      }}
    />
  );
}
