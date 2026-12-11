import type { CheckoffResultList, FarmPrinterList } from "@print-partner/rust-client";
import { useQuery, type UseQueryResult } from "@tanstack/react-query";
import { useEffect, useRef, useState } from "react";
import { Link } from "react-router";
import { checkoffQuery } from "../core/checkoff";
import { useModule } from "../core/modules";
import { readCore } from "../core/rust";
import { useConnection } from "../frame/connection";
import { DetailSheet } from "../frame/DetailSheet";
import { queryScreenState } from "../screen/queryState";
import { LoadedAt, ScreenTemplate, type ScreenState } from "../screen/ScreenTemplate";
import { PrinterStatus } from "../status/PrinterStatus";
import {
  CancelPrintButton,
  useCancelPrint,
  watchingJob,
  type CancelTarget,
} from "../status/CancelPrintDialog";
import { FarmSendQueue } from "./FarmSendQueue";
import { FleetSpoolsPanel } from "./FleetSpoolsPanel";
import { LoadedSlotsPicker } from "./LoadedSlotsPicker";
import { usePrinterStream, type PrinterStreamView, type StreamPrinter } from "./printerStream";
import { BED_WORDS, EXECUTION_WORDS, reasonText, type IntegrationKind } from "./words";

type FarmPrinter = FarmPrinterList["printers"][number];

/**
 * `GET /api/v2/printers` once, for each printer's model and integration. State after that
 * comes from `/ws/printers`, so this read never polls; it reads again only when the stream
 * names a printer it does not contain.
 */
const printersQuery = {
  queryKey: ["core", "printers"],
  queryFn: ({ signal }: { signal: AbortSignal }) => readCore("listPrinters", {}, signal),
  staleTime: Infinity,
} as const;

/** One row: the stream's live state over the farm read's details. */
type Row = {
  id: string;
  name: string;
  model: string | null;
  kind: IntegrationKind | null;
  state: FarmPrinter["state"];
  reason: FarmPrinter["reason"];
  progress: number | null;
  lastHeardAt: string | null;
  /** Stored slots from the farm read; null until it lists this printer. */
  loaded: FarmPrinter["loaded_filaments"] | null;
};

/** Execution states in which the core is not hearing from the printer. */
const NOT_HEARD = new Set<FarmPrinter["state"]["execution"]>(["unreachable", "not_set_up", "manual"]);

/**
 * The stream sends a printer only when its state changes, so a printer that keeps
 * answering was last heard as of the stream's last frame, not at its last change.
 */
function heardAt(p: StreamPrinter, receivedAt: number | null): string | null {
  // A reason means the printer is not answering (awaiting status, unwatched, unreachable).
  if (p.reason || NOT_HEARD.has(p.display.execution) || receivedAt === null || !p.last_heard_at) {
    return p.last_heard_at ?? null;
  }
  return new Date(Math.max(Date.parse(p.last_heard_at) || 0, receivedAt)).toISOString();
}

/**
 * Once the stream has sent a snapshot it decides which printers exist and their state;
 * the farm read adds the model and integration. Before that, the farm read alone.
 */
function farmRows(read: FarmPrinter[], stream: PrinterStreamView): Row[] {
  const details = new Map(read.map((p) => [p.id, p]));
  if (!stream.printers) {
    return read.map((p) => ({
      id: p.id,
      name: p.name,
      model: p.model,
      kind: p.integration?.kind ?? null,
      state: p.state,
      reason: p.reason,
      progress: p.progress_percent,
      lastHeardAt: p.last_heard_at,
      loaded: p.loaded_filaments,
    }));
  }
  return stream.printers.map((p) => {
    const detail = details.get(p.id);
    return {
      id: p.id,
      name: p.name,
      model: detail?.model ?? null,
      kind: detail?.integration?.kind ?? null,
      state: p.display,
      reason: p.reason ?? null,
      progress: p.progress_percent ?? null,
      lastHeardAt: heardAt(p, stream.receivedAt),
      loaded: detail?.loaded_filaments ?? null,
    };
  });
}

function Time({ iso }: { iso: string }) {
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return <>{iso}</>;
  const text = new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "short" }).format(date);
  return <time dateTime={date.toISOString()}>{text}</time>;
}

/** Says when the live printer stream is not current, and from when the shown state is. */
function StreamNotice({ stream, readAt }: { stream: PrinterStreamView; readAt: number | undefined }) {
  if (stream.status === "live") return null;
  if (stream.status === "connecting" && stream.printers === null) {
    return <p className="pp-muted">Connecting to live printer updates.</p>;
  }
  const at = stream.receivedAt ?? readAt;
  return (
    <div role="status" className="pp-banner" data-kind="stale">
      <p>
        Live printer updates are down, so these are the last-known states.{" "}
        <LoadedAt prefix="Last known at" at={at} /> Print Partner keeps trying to reconnect.
      </p>
    </div>
  );
}

type Results = CheckoffResultList["results"] | undefined;
type OnCancel = (target: CancelTarget & { job: NonNullable<CancelTarget["job"]> }) => void;

function PrinterDetails({
  row,
  results,
  onCancel,
  onClose,
}: {
  row: Row;
  results: Results;
  onCancel: OnCancel;
  onClose: () => void;
}) {
  return (
    <DetailSheet title={row.name} onClose={onClose}>
      <dl className="pp-sheet-facts">
        <dt>Model</dt>
        <dd>{row.model ?? "Model not loaded"}</dd>
        <dt>Status</dt>
        <dd>
          <PrinterStatus state={row.state.display} />
          {row.reason && <span className="pp-fact-detail">{reasonText(row.reason, row.kind)}</span>}
        </dd>
        <dt>Execution</dt>
        <dd>
          {EXECUTION_WORDS[row.state.execution]}
          {row.progress !== null && <span className="num"> {row.progress}%</span>}
        </dd>
        <dt>Bed</dt>
        <dd>{BED_WORDS[row.state.bed_clear]}</dd>
        <dt>Last heard</dt>
        <dd>{row.lastHeardAt ? <Time iso={row.lastHeardAt} /> : "Never"}</dd>
      </dl>
      <div className="pp-dialog-actions">
        <CancelPrintButton
          target={{
            printerId: row.id,
            printerName: row.name,
            kind: row.kind,
            execution: row.state.execution,
            progress: row.progress,
            job: watchingJob(results, row.id),
          }}
          onOpen={onCancel}
        />
      </div>
      {row.loaded ? (
        <LoadedSlotsPicker key={row.id} printerId={row.id} loaded={row.loaded} />
      ) : (
        <p className="pp-muted">Loaded filament is not read yet.</p>
      )}
    </DetailSheet>
  );
}

function PrintersTable({
  rows,
  results,
  onCancel,
}: {
  rows: Row[];
  results: Results;
  onCancel: OnCancel;
}) {
  const [openId, setOpenId] = useState<string | null>(null);
  // The sheet follows the live row, so it shows the stream's latest state while open.
  const open = rows.find((row) => row.id === openId);
  return (
    <>
      <table className="pp-farm-table" aria-label="Printers">
        <thead>
          <tr>
            <th scope="col">Printer</th>
            <th scope="col">Status</th>
            <th scope="col">Execution</th>
            <th scope="col">Bed</th>
            <th scope="col">Last heard</th>
          </tr>
        </thead>
        <tbody>
          {rows.map((row) => (
            <tr key={row.id} data-printer={row.id}>
              <th scope="row">
                <button
                  type="button"
                  className="pp-row-open"
                  aria-haspopup="dialog"
                  onClick={() => setOpenId(row.id)}
                >
                  {row.name}
                </button>
                <span className="pp-fact-detail">{row.model ?? "Model not loaded"}</span>
              </th>
              <td data-label="Status">
                <PrinterStatus state={row.state.display} />
                {row.reason && (
                  <span className="pp-fact-detail">{reasonText(row.reason, row.kind)}</span>
                )}
              </td>
              <td data-label="Execution">
                {EXECUTION_WORDS[row.state.execution]}
                {row.progress !== null && <span className="num"> {row.progress}%</span>}
              </td>
              <td data-label="Bed">{BED_WORDS[row.state.bed_clear]}</td>
              <td data-label="Last heard">
                {row.lastHeardAt ? <Time iso={row.lastHeardAt} /> : <span className="pp-muted">Never</span>}
              </td>
            </tr>
          ))}
        </tbody>
      </table>
      {open && (
        <PrinterDetails
          row={open}
          results={results}
          onCancel={onCancel}
          onClose={() => setOpenId(null)}
        />
      )}
    </>
  );
}

/** Says the farm read failed while the stream still shows printers, with a Retry. */
function DetailsNotice({ query, live }: { query: UseQueryResult<unknown>; live: boolean }) {
  if (!query.isError) return null;
  return (
    <div role="alert" className="pp-banner" data-kind="error">
      <p>
        Could not load printer models and integrations.{" "}
        {live ? "States are live from the printer stream." : "States are the last the printer stream sent."}
      </p>
      <p className="pp-banner-detail">{query.error.message}</p>
      <button type="button" className="pp-button" onClick={() => void query.refetch()}>
        Retry
      </button>
    </div>
  );
}

/**
 * Once the stream has sent a snapshot, it is what the screen shows, and its last frame
 * time is the time every banner names. Before that, the farm read alone decides.
 */
function farmState(
  stream: PrinterStreamView,
  printers: UseQueryResult<FarmPrinterList>,
  connection: ReturnType<typeof useConnection>,
): ScreenState<Row[]> {
  if (stream.printers) {
    const rows = farmRows(printers.data?.printers ?? [], stream);
    if (connection === "offline") {
      return { kind: "offline", lastData: rows, updatedAt: stream.receivedAt ?? undefined };
    }
    return rows.length === 0 ? { kind: "empty" } : { kind: "ready", data: rows };
  }
  const state = queryScreenState(printers, connection, (data) => data.printers.length === 0);
  if (state.kind === "ready") return { kind: "ready", data: farmRows(state.data.printers, stream) };
  if (state.kind === "error" || state.kind === "offline") {
    const lastData = state.lastData && farmRows(state.lastData.printers, stream);
    return { ...state, lastData };
  }
  return state;
}

/** Farm: every configured printer with one honest state, kept live by `/ws/printers`. */
export function FarmScreen() {
  const connection = useConnection();
  const farm = useModule("farm");
  const stream = usePrinterStream();
  const printers = useQuery(printersQuery);
  const results = useQuery({ ...checkoffQuery, enabled: farm?.state === "on" });
  const cancel = useCancelPrint();
  const asked = useRef(new Set<string>());
  const { data, isFetching, refetch } = printers;
  useEffect(() => {
    if (!stream.printers || !data || isFetching) return;
    const known = new Set(data.printers.map((p) => p.id));
    const added = stream.printers.filter((p) => !known.has(p.id) && !asked.current.has(p.id));
    if (added.length === 0) return;
    for (const p of added) asked.current.add(p.id);
    void refetch();
  }, [stream.printers, data, isFetching, refetch]);
  const state: ScreenState<Row[]> =
    farm?.state === "off"
      ? { kind: "module-off", module: "Farm", wouldShow: "every printer and its state" }
      : farmState(stream, printers, connection);
  return (
    <>
      <ScreenTemplate
        title="Farm"
        state={state}
        renderData={(rows) => (
          <>
            {state.kind !== "offline" && (
              <StreamNotice stream={stream} readAt={printers.dataUpdatedAt || undefined} />
            )}
            {stream.printers && <DetailsNotice query={printers} live={stream.status === "live"} />}
            <PrintersTable rows={rows} results={results.data?.results} onCancel={cancel.open} />
            <p>
              <Link to="/farm/match" className="pp-link">
                Match prints the app could not match
              </Link>
            </p>
            <p>
              <Link to="/farm/log" className="pp-link">
                Farm log
              </Link>
            </p>
          </>
        )}
        empty={{
          message: "No printers yet. Printers you add in Settings appear here.",
          action: (
            <Link to="/settings#printers" className="pp-link">
              Add a printer in Settings
            </Link>
          ),
        }}
      />
      {farm?.state === "on" && (
        <FarmSendQueue printers={stream.printers ?? printers.data?.printers ?? []} />
      )}
      {farm?.state === "on" && <FleetSpoolsPanel />}
      {cancel.dialog}
    </>
  );
}
