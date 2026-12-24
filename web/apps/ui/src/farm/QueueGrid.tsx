import type { ReorderSendRequest } from "@print-partner/rust-client";
import {
  useEffect,
  useId,
  useRef,
  useState,
  type KeyboardEvent,
  type ReactNode,
  type RefObject,
} from "react";
import { Link } from "react-router";
import { VirtualizedPartsList } from "../screen/VirtualizedPartsList";
import { writeCore } from "../core/rust";
import { sendStatus, type QueuedSend } from "../core/sendQueue";
import { OFFLINE_REASON, useConnection } from "../frame/connection";
import {
  isRequeueKey,
  noAnswer,
  oncePerPress,
  requeueable,
  useAnnouncer,
  useQueueChange,
  useRecordUndo,
  useRequeue,
} from "../screen/queueUndo";
import { useReducedMotion } from "../theme/useReducedMotion";
import { MoveToPrinter } from "./MoveToPrinter";
import { notMoved, plates } from "./queueMove";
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

const isQueued = (row: Row) => row.item.state === "queued";

type FocusNext = { id: string; after: "mount" } | { id: string; after: "reread"; version: number };

function typingIn(target: EventTarget) {
  return (
    target instanceof HTMLElement &&
    (target.isContentEditable ||
      target instanceof HTMLTextAreaElement ||
      (target instanceof HTMLInputElement &&
        !["checkbox", "radio", "button"].includes(target.type)))
  );
}

function rowShortcut(event: KeyboardEvent<HTMLElement>) {
  const { key } = event;
  const arrow = key === "ArrowUp" || key === "ArrowDown";
  if (key === "Escape" || (event.shiftKey && arrow)) return true;
  if (event.altKey && (arrow || key === "Home")) return true;
  if (typingIn(event.target)) return false;
  return isRequeueKey(event) || ((event.ctrlKey || event.metaKey) && key.toLowerCase() === "a");
}

function RequeueButton(props: {
  filename: string;
  off: boolean;
  reasonId: string | undefined;
  onClick: () => void;
}) {
  return (
    <button
      type="button"
      className="pp-button pp-queue-step"
      aria-label={`Re-queue: ${props.filename}`}
      aria-keyshortcuts="Q"
      aria-disabled={props.off || undefined}
      aria-describedby={props.reasonId}
      {...oncePerPress(props.onClick)}
    >
      Re-queue
    </button>
  );
}

function RequeueReason({ id, reason, rows }: { id: string; reason: string | null; rows: Row[] }) {
  if (!reason || !rows.some((row) => requeueable(row.item))) return null;
  return (
    <p id={id} className="pp-mutation-reason">
      Re-queue is off: {reason}
    </p>
  );
}

/**
 * `texts` can be of more than one change: an answer can come after that of a later one. Each is an
 * alert of its own, so a new one is read out alone.
 */
function Notice(props: {
  texts: readonly string[];
  button: RefObject<HTMLButtonElement | null>;
  onReload: () => void;
}) {
  if (props.texts.length === 0) return null;
  return (
    <div className="pp-queue-notice">
      <div>
        {props.texts.map((text, at) => (
          <p key={at} role="alert">
            {text}
          </p>
        ))}
      </div>
      <button ref={props.button} type="button" className="pp-button" onClick={props.onReload}>
        Reload queue
      </button>
    </div>
  );
}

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
  const offline = useConnection() === "offline";
  const reduced = useReducedMotion();
  const toolbarReason = useId();
  const [selected, setSelected] = useState<ReadonlySet<string>>(() => new Set());
  const [cursor, setCursor] = useState<string | null>(null);
  const [anchor, setAnchor] = useState<string | null>(null);
  const [openId, setOpenId] = useState<string | null>(null);
  const [picking, setPicking] = useState(false);
  const [said, say] = useAnnouncer();
  /** What changes that did not go through, or may not have, say until the next one is sent. */
  const [notices, setNotices] = useState<readonly string[]>([]);
  const addNotice = (text: string) => setNotices((before) => [...before, text]);
  const [moved, setMoved] = useState<string | null>(null);
  /** The row that takes focus once it is mounted and the queue read is at least `version`. */
  const [focusNext, setFocusNext] = useState<FocusNext | null>(null);
  const recordUndo = useRecordUndo();
  const requeue = useRequeue();
  const requeueReason = useId();
  const rowEls = useRef(new Map<string, HTMLTableRowElement>());

  const queuedIds = rows.filter(isQueued).map((row) => row.item.id);
  const chosen = rows.filter((row) => isQueued(row) && selected.has(row.item.id));
  const active = rows.some((row) => row.item.id === cursor) ? cursor : (rows[0]?.item.id ?? null);
  const blocked = offline ? OFFLINE_REASON : version === undefined ? NO_VERSION : null;
  const requeueBlocked = requeue.blocked(version);

  // A reordered row takes focus only after the reread that puts it in its new place lands;
  // focusing it earlier loses focus when React moves the row.
  useEffect(() => {
    if (!focusNext) return;
    if (focusNext.after === "reread" && (version === undefined || version < focusNext.version))
      return;
    const listed = rows.some((row) => row.item.id === focusNext.id);
    // A row that left the view (a filter hid it) hands focus to the first row instead.
    const el = rowEls.current.get(listed ? focusNext.id : (rows[0]?.item.id ?? ""));
    if (!el) {
      if (!listed) setFocusNext(null);
      return;
    }
    setFocusNext(null);
    el.focus({ preventScroll: true });
    el.scrollIntoView?.({ block: "nearest", behavior: reduced ? "auto" : "smooth" });
  }, [focusNext, version, rows, reduced]);

  // Rows filtered out or no longer queued leave the selection, and a gone anchor is dropped.
  const queuedKey = queuedIds.join("\u0000");
  useEffect(() => {
    const visible = new Set(queuedKey.split("\u0000"));
    setSelected((prev) => {
      const next = new Set([...prev].filter((id) => visible.has(id)));
      return next.size === prev.size ? prev : next;
    });
    setAnchor((prev) => (prev !== null && visible.has(prev) ? prev : null));
  }, [queuedKey]);

  // The picker closes when polling leaves no selected plate to move.
  useEffect(() => {
    if (picking && chosen.length === 0) setPicking(false);
  }, [picking, chosen.length]);

  // The plates that the toolbar or the picker was for can go from view, and it with them. Its focus
  // then goes to what says why, or stays in the grid.
  const reload = useRef<HTMLButtonElement>(null);
  const none = useRef<HTMLParagraphElement>(null);
  const isChoosing = picking || chosen.length > 0;
  const wasChoosing = useRef(false);
  useEffect(() => {
    const isDone = wasChoosing.current && !isChoosing;
    wasChoosing.current = isChoosing;
    if (!isDone || document.activeElement !== document.body) return;
    const row = rowEls.current.get(active ?? "");
    (reload.current ?? row ?? none.current)?.focus({ preventScroll: true });
  }, [isChoosing, active]);

  const reorder = useQueueChange({
    name: "reorder",
    send: ({
      item,
      body,
    }: {
      item: QueuedSend;
      body: ReorderSendRequest;
      whose: string;
      said: string;
    }) => writeCore("reorderQueuedSend", { id: item.id }, body),
    onAnswer: (receipt, { item, said }) => {
      setFocusNext({ id: item.id, after: "reread", version: receipt.version });
      setMoved(reduced ? null : item.id);
      say(said);
      recordUndo("reorder", receipt, said.replace(/\.$/, ""));
    },
    onFail: (error, { item: { filename }, whose }, lost) => {
      if (lost) addNotice(noAnswer(`${filename} may have moved in ${whose}`, error));
      else addNotice(notMoved(`${filename} in ${whose}`, error));
    },
  });

  const step = (row: Row, how: Step) => {
    if (blocked) return say(blocked);
    if (reorder.pending || version === undefined) return;
    const { item } = row;
    const line = all.filter((q) => q.state === "queued" && q.printer_id === item.printer_id);
    const at = line.findIndex((q) => q.id === item.id);
    const to = how === "down" ? at + 1 : how === "up" ? at - 1 : 0;
    const whose = `${row.filter.printer.label}'s queue`;
    if (to < 0 || to >= line.length || to === at) {
      return say(`${item.filename} is already ${how === "down" ? "last" : "first"} in ${whose}.`);
    }
    setNotices([]);
    const body: ReorderSendRequest =
      how === "top"
        ? { expected_version: version, to_top: true }
        : { expected_version: version, position: to };
    const words =
      how === "top"
        ? `Moved ${item.filename} to the top of ${whose}.`
        : `Moved ${item.filename} ${how} to ${to + 1} of ${line.length} in ${whose}.`;
    reorder.change({ item, body, whose, said: words }, version);
  };

  const select = (ids: Iterable<string>) => setSelected(new Set(ids));
  const clear = () => {
    select([]);
    setAnchor(null);
  };
  const toggle = (id: string) => {
    const next = new Set(selected);
    if (!next.delete(id)) next.add(id);
    setSelected(next);
    setAnchor(id);
  };
  const range = (from: string, to: string) => {
    const ids = rows.map((row) => row.item.id);
    const [a, b] = [ids.indexOf(from), ids.indexOf(to)].sort((x, y) => x - y);
    if (a === undefined || b === undefined || a < 0) return [];
    return rows
      .slice(a, b + 1)
      .filter(isQueued)
      .map((row) => row.item.id);
  };

  const cursorTo = (row: Row, next: Row | undefined, extend: boolean) => {
    if (!next) return;
    // A row outside the rendered window is pinned, then focused once it mounts.
    const el = rowEls.current.get(next.item.id);
    if (el) el.focus();
    else setFocusNext({ id: next.item.id, after: "mount" });
    if (!extend) return;
    const from = anchor !== null && rows.some((r) => r.item.id === anchor) ? anchor : row.item.id;
    select(range(from, next.item.id));
    setAnchor(from);
  };

  /** Selection and cursor keys; true when the key was one of them. */
  const navigate = (event: KeyboardEvent<HTMLTableRowElement>, row: Row, index: number) => {
    const { key } = event;
    if (key === "ArrowUp" || key === "ArrowDown") {
      cursorTo(row, rows[index + (key === "ArrowUp" ? -1 : 1)], event.shiftKey);
    } else if (key === " " && isQueued(row)) {
      if (!event.repeat) toggle(row.item.id);
    } else if ((event.ctrlKey || event.metaKey) && key.toLowerCase() === "a") {
      select(queuedIds);
      say(`${plates(queuedIds.length)} selected.`);
    } else if (key === "Escape" && chosen.length > 0) {
      clear();
      say("Selection cleared.");
    } else if (isRequeueKey(event)) {
      if (!requeueable(row.item)) return false;
      if (!event.repeat) requeue.requeue(row.item, row.filter.printer.label, version);
    } else if (key === "Enter") {
      setOpenId(row.item.id);
    } else return false;
    return true;
  };

  const onKey = (event: KeyboardEvent<HTMLTableRowElement>, row: Row, index: number) => {
    if (event.target !== event.currentTarget && !rowShortcut(event)) return;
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
          <button type="button" className="pp-button" onClick={clear}>
            Clear selection
          </button>
          {blocked && (
            <p id={toolbarReason} className="pp-mutation-reason">
              {blocked}
            </p>
          )}
        </div>
      )}
      <Notice
        texts={notices}
        button={reload}
        onReload={() => {
          setNotices([]);
          onReload();
        }}
      />
      {rows.length === 0 ? (
        <p ref={none} tabIndex={-1}>
          No sends match these filters.
        </p>
      ) : (
        <table
          className="pp-farm-table pp-queue-grid"
          role="grid"
          aria-label="Send queue"
          aria-multiselectable="true"
          aria-rowcount={rows.length + 1}
          aria-busy={busy || reorder.pending || undefined}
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
            pinned={focusNext ? new Set([focusNext.id]) : undefined}
            releaseOnBlur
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
                    {requeueable(item) && (
                      <RequeueButton
                        filename={item.filename}
                        reasonId={requeueBlocked ? requeueReason : undefined}
                        off={Boolean(requeueBlocked) || requeue.pending}
                        onClick={() => requeue.requeue(item, filter.printer.label, version)}
                      />
                    )}
                    {queued && (
                      <div className="pp-queue-order">
                        {(["up", "down", "top"] as const).map((how) => (
                          <button
                            key={how}
                            type="button"
                            className="pp-button pp-queue-step"
                            aria-label={`${STEP_WORDS[how]}: ${item.filename}`}
                            aria-disabled={blocked || reorder.pending ? true : undefined}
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
      )}
      <p role="status" aria-live="polite" className="pp-visually-hidden">
        {said}
      </p>
      <RequeueReason id={requeueReason} reason={requeueBlocked} rows={rows} />
      {requeue.feedback}
      {open && renderDetails(open, () => setOpenId(null))}
      {picking && chosen.length > 0 && version !== undefined && (
        <MoveToPrinter
          items={chosen.map((row) => row.item)}
          version={version}
          onClose={() => setPicking(false)}
          onSend={() => setNotices([])}
          onStopped={addNotice}
          onMoved={(summary, isOpen) => {
            if (summary) say(summary);
            if (!isOpen) return;
            clear();
            // The toolbar that opened the picker is gone, so focus returns to the grid's row.
            const back = active ?? queuedIds[0];
            if (back) setFocusNext({ id: back, after: "mount" });
          }}
        />
      )}
    </>
  );
}
