import type { ReorderSendRequest } from "@print-partner/rust-client";
import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useEffect, useId, useRef, useState, type KeyboardEvent, type ReactNode } from "react";
import { Link } from "react-router";
import { VirtualizedPartsList } from "../screen/VirtualizedPartsList";
import { CoreError } from "../core/client";
import { writeCore } from "../core/rust";
import { sendStatus, type QueuedSend } from "../core/sendQueue";
import { reason } from "../core/writes";
import { OFFLINE_REASON, useConnection } from "../frame/connection";
import { useReducedMotion } from "../theme/useReducedMotion";
import { MoveToPrinter } from "./MoveToPrinter";
import { plates } from "./queueMove";
import type { FilterRow } from "./queueFilters";
import "./queue-move.css";

export type Row = { item: QueuedSend; filter: FilterRow };
type Step = "up" | "down" | "top";

const STEP_WORDS: Record<Step, string> = { up: "Move up", down: "Move down", top: "Move to top" };
const REORDER_KEYS: Partial<Record<string, Step>> = {
  ArrowUp: "up",
  ArrowDown: "down",
  Home: "top",
};
const NO_VERSION = "The core did not report the queue version, so moves are off. Reload the queue.";
const CONFLICT =
  "The queue changed since it was loaded, so nothing moved. Reload the queue and try again.";

const isQueued = (row: Row) => row.item.state === "queued";

/**
 * The Send queue as a multi-select grid. Queued plates can be selected (click, Space,
 * Shift+Up/Down, Ctrl+A, Esc clears), moved to another printer in bulk, or reordered within
 * their printer with Alt+Up, Alt+Down and Alt+Home. Focus follows a reordered row.
 */
export function QueueGrid({
  rows,
  all,
  version,
  busy,
  onReload,
  renderDetails,
}: {
  rows: Row[];
  /** Every listed send, filtered or not: a reorder counts places in the printer's whole queue. */
  all: readonly QueuedSend[];
  version: number | undefined;
  busy: boolean;
  onReload: () => void;
  renderDetails: (row: Row, onClose: () => void) => ReactNode;
}) {
  const queryClient = useQueryClient();
  const offline = useConnection() === "offline";
  const reduced = useReducedMotion();
  const toolbarReason = useId();
  const [selected, setSelected] = useState<ReadonlySet<string>>(() => new Set());
  const [cursor, setCursor] = useState<string | null>(null);
  const [anchor, setAnchor] = useState<string | null>(null);
  const [openId, setOpenId] = useState<string | null>(null);
  const [picking, setPicking] = useState(false);
  const [said, setSaid] = useState("");
  const [notice, setNotice] = useState<string | null>(null);
  const [moved, setMoved] = useState<string | null>(null);
  const follow = useRef<string | null>(null);
  const rowEls = useRef(new Map<string, HTMLTableRowElement>());

  const queuedIds = rows.filter(isQueued).map((row) => row.item.id);
  const chosen = rows.filter((row) => isQueued(row) && selected.has(row.item.id));
  const active = rows.some((row) => row.item.id === cursor) ? cursor : (rows[0]?.item.id ?? null);
  const blocked = offline ? OFFLINE_REASON : version === undefined ? NO_VERSION : null;

  // Focus follows a reordered row once the queue read puts it in its new place.
  useEffect(() => {
    const id = follow.current;
    const el = id ? rowEls.current.get(id) : undefined;
    if (!el) return;
    follow.current = null;
    el.focus({ preventScroll: true });
    el.scrollIntoView?.({ block: "nearest", behavior: reduced ? "auto" : "smooth" });
  }, [rows, reduced]);

  const failed = (error: Error) =>
    setNotice(
      error instanceof CoreError && error.code === "version_changed" ? CONFLICT : reason(error),
    );

  const reorder = useMutation({
    mutationFn: ({ item, body }: { item: QueuedSend; body: ReorderSendRequest; said: string }) =>
      writeCore("reorderQueuedSend", { id: item.id }, body),
    onSuccess: async (_receipt, { item, said }) => {
      follow.current = item.id;
      setMoved(reduced ? null : item.id);
      setSaid(said);
      await queryClient.invalidateQueries({ queryKey: ["core", "send-queue"] });
      void queryClient.invalidateQueries({ queryKey: ["core", "schedule"] });
    },
    onError: failed,
  });

  const step = (row: Row, how: Step) => {
    if (blocked) return setSaid(blocked);
    if (reorder.isPending || version === undefined) return;
    const { item } = row;
    const line = all.filter((q) => q.state === "queued" && q.printer_id === item.printer_id);
    const at = line.findIndex((q) => q.id === item.id);
    const to = how === "down" ? at + 1 : how === "up" ? at - 1 : 0;
    const whose = `${row.filter.printer.label}'s queue`;
    if (to < 0 || to >= line.length || to === at) {
      return setSaid(
        `${item.filename} is already ${how === "down" ? "last" : "first"} in ${whose}.`,
      );
    }
    setNotice(null);
    const body: ReorderSendRequest =
      how === "top"
        ? { expected_version: version, to_top: true }
        : { expected_version: version, position: to };
    const words =
      how === "top"
        ? `Moved ${item.filename} to the top of ${whose}.`
        : `Moved ${item.filename} ${how} to ${to + 1} of ${line.length} in ${whose}.`;
    reorder.mutate({ item, body, said: words });
  };

  const select = (ids: Iterable<string>) => setSelected(new Set(ids));
  const toggle = (id: string) => {
    const next = new Set(selected);
    if (!next.delete(id)) next.add(id);
    setSelected(next);
    setAnchor(id);
  };
  const range = (from: string, to: string) => {
    const ids = rows.map((row) => row.item.id);
    const [a, b] = [ids.indexOf(from), ids.indexOf(to)].sort((x, y) => x - y);
    return rows
      .slice(a, b + 1)
      .filter(isQueued)
      .map((row) => row.item.id);
  };

  const cursorTo = (row: Row, next: Row | undefined, extend: boolean) => {
    if (!next) return;
    rowEls.current.get(next.item.id)?.focus();
    if (!extend) return;
    select(range(anchor ?? row.item.id, next.item.id));
    if (!anchor) setAnchor(row.item.id);
  };

  /** Selection and cursor keys; true when the key was one of them. */
  const navigate = (event: KeyboardEvent<HTMLTableRowElement>, row: Row, index: number) => {
    const { key } = event;
    if (key === "ArrowUp" || key === "ArrowDown") {
      cursorTo(row, rows[index + (key === "ArrowUp" ? -1 : 1)], event.shiftKey);
    } else if (key === " " && isQueued(row)) {
      toggle(row.item.id);
    } else if ((event.ctrlKey || event.metaKey) && key.toLowerCase() === "a") {
      select(queuedIds);
      setSaid(`${plates(queuedIds.length)} selected.`);
    } else if (key === "Escape" && selected.size > 0) {
      select([]);
      setSaid("Selection cleared.");
    } else if (key === "Enter") {
      setOpenId(row.item.id);
    } else return false;
    return true;
  };

  const onKey = (event: KeyboardEvent<HTMLTableRowElement>, row: Row, index: number) => {
    if (event.target !== event.currentTarget) return;
    const how = event.altKey && isQueued(row) ? REORDER_KEYS[event.key] : undefined;
    if (how) step(row, how);
    if (how || navigate(event, row, index)) event.preventDefault();
  };

  const open = rows.find((row) => row.item.id === openId);
  return (
    <>
      {chosen.length > 0 && (
        <div className="pp-queue-bulk" role="group" aria-label="Selected plates">
          <p className="pp-queue-bulk-count">{chosen.length} selected</p>
          <button
            type="button"
            className="pp-button pp-button-primary"
            aria-haspopup="dialog"
            aria-disabled={blocked ? true : undefined}
            aria-describedby={blocked ? toolbarReason : undefined}
            onClick={blocked ? undefined : () => setPicking(true)}
          >
            Move to printer…
          </button>
          <button type="button" className="pp-button" onClick={() => select([])}>
            Clear selection
          </button>
          {blocked && (
            <p id={toolbarReason} className="pp-mutation-reason">
              {blocked}
            </p>
          )}
        </div>
      )}
      {notice && (
        <div className="pp-queue-notice" role="alert">
          <p>{notice}</p>
          <button
            type="button"
            className="pp-button"
            onClick={() => {
              setNotice(null);
              onReload();
            }}
          >
            Reload queue
          </button>
        </div>
      )}
      <table
        className="pp-farm-table pp-queue-grid"
        role="grid"
        aria-label="Send queue"
        aria-multiselectable="true"
        aria-rowcount={rows.length + 1}
        aria-busy={busy || reorder.isPending || undefined}
      >
        <thead>
          <tr aria-rowindex={1}>
            <th scope="col">
              <span className="pp-visually-hidden">Select</span>
            </th>
            <th scope="col">Build</th>
            <th scope="col">File</th>
            <th scope="col">Printer</th>
            <th scope="col">State</th>
            <th scope="col">Order</th>
          </tr>
        </thead>
        <VirtualizedPartsList
          as="tbody"
          columns={6}
          items={rows}
          getKey={(row) => row.item.id}
          renderItem={(row, index) => {
            const { item, filter } = row;
            const build = item.profile_id;
            const queued = isQueued(row);
            return (
              <tr
                ref={(el) => {
                  if (el) rowEls.current.set(item.id, el);
                  else rowEls.current.delete(item.id);
                }}
                aria-rowindex={index + 2}
                aria-selected={queued ? selected.has(item.id) : undefined}
                tabIndex={active === item.id ? 0 : -1}
                data-moved={moved === item.id ? "" : undefined}
                onFocus={(event) => event.target === event.currentTarget && setCursor(item.id)}
                onKeyDown={(event) => onKey(event, row, index)}
                onAnimationEnd={() => setMoved(null)}
              >
                <td className="pp-queue-select">
                  {queued && (
                    <input
                      type="checkbox"
                      aria-label={`Select ${item.filename}`}
                      checked={selected.has(item.id)}
                      onChange={() => undefined}
                      onClick={(event) => {
                        if (event.shiftKey && anchor) select(range(anchor, item.id));
                        else toggle(item.id);
                      }}
                    />
                  )}
                </td>
                <th scope="row">
                  {filter.build.label}
                  {build !== null && (
                    <span className="pp-fact-detail">
                      <Link
                        to={`/builds/${build}/production`}
                        className="pp-link"
                        aria-label={`Open Production for ${filter.build.label}`}
                      >
                        Production
                      </Link>
                    </span>
                  )}
                </th>
                <td data-label="File">
                  <button
                    type="button"
                    className="pp-row-open"
                    aria-haspopup="dialog"
                    onClick={() => setOpenId(item.id)}
                  >
                    {item.filename}
                  </button>
                </td>
                <td data-label="Printer">{filter.printer.label}</td>
                <td data-label="State">{sendStatus(item)}</td>
                <td>
                  {queued && (
                    <div className="pp-queue-order">
                      {(["up", "down", "top"] as const).map((how) => (
                        <button
                          key={how}
                          type="button"
                          className="pp-button pp-queue-step"
                          aria-label={`${STEP_WORDS[how]}: ${item.filename}`}
                          aria-disabled={blocked || reorder.isPending ? true : undefined}
                          onClick={() => step(row, how)}
                        >
                          {STEP_WORDS[how]}
                        </button>
                      ))}
                    </div>
                  )}
                </td>
              </tr>
            );
          }}
        />
      </table>
      <p role="status" aria-live="polite" className="pp-visually-hidden">
        {said}
      </p>
      {open && renderDetails(open, () => setOpenId(null))}
      {picking && version !== undefined && (
        <MoveToPrinter
          items={chosen.map((row) => row.item)}
          version={version}
          onClose={() => setPicking(false)}
          onConflict={() => {
            setPicking(false);
            setNotice(CONFLICT);
          }}
          onMoved={(summary) => {
            setPicking(false);
            select([]);
            setSaid(summary);
            setNotice(null);
          }}
        />
      )}
    </>
  );
}
