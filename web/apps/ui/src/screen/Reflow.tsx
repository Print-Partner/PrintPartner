import type { ReflowResult, ScheduleView } from "@print-partner/rust-client";
import { useIsMutating, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { use, useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { CoreError } from "../core/client";
import { writeCore } from "../core/rust";
import { scheduleQuery } from "../core/schedule";
import { reason, resendable } from "../core/writes";
import { OFFLINE_REASON, useConnection } from "../frame/connection";
import { Dialog } from "../frame/Dialog";
import { endPress } from "../frame/press";
import { SingleKeys, useScreenKey } from "../frame/useShortcuts";
import { durationText, plural } from "./plate";
import {
  forgetUndo,
  lastWriteId,
  oncePerPress,
  QUEUE_CHANGE,
  rereadQueue,
  useAnnouncer,
  useLastWriteId,
  useRecordUndo,
} from "./queueUndo";
import "./reflow.css";

type Preview = Extract<ReflowResult, { mode: "preview" }>;
type Move = Preview["moves"][number];
type Skip = Preview["skipped"][number];
type Block = ScheduleView["printers"][number]["blocks"][number];
type Printers = readonly { id: string; name: string }[];

const SKIP_WORDS: Record<Skip["reason_code"], string> = {
  profile_mismatch: "Profile mismatch",
  nozzle_mismatch: "Nozzle mismatch",
  printer_offline: "Printer offline",
  printer_busy: "Printer busy",
  wrong_filament: "Wrong filament",
  spool_too_light: "Spool too light",
};

const QUEUE_CHANGED =
  "The queue, a printer or a spool changed since this preview, so nothing moved. Preview again to see the new plan.";
const PREVIEW_GONE =
  "The core no longer has this preview. It may have been applied already, so check the queue. Preview again to see the plan as it is now.";

const APPLY = [...QUEUE_CHANGE, "reflow"] as const;
const APPLYING = "A Reflow is still being applied. What came of it will show here.";

/**
 * What came of the last Apply. It outlives the dialog and the screen, which can go before the
 * answer. `failed` says when Apply was pressed, so it stays true, and shows until the user
 * dismisses it or applies again. `moved` is for screen readers, until `write` is no longer the
 * last queue write: the queue's Undo step shows the rest.
 */
type Outcome = { failed: string } | { moved: string; write: number } | null;
const outcomeQuery = {
  queryKey: ["ui", "reflow-outcome"] as const,
  queryFn: (): Outcome => null,
  initialData: null as Outcome,
  staleTime: Infinity,
  gcTime: Infinity,
};
const when = new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "short" });

async function readPreview(): Promise<Preview> {
  const answer = await writeCore("reflowSendQueue", {}, { mode: "preview" });
  if (answer.mode !== "preview") throw new Error("The core did not answer with a preview.");
  return answer;
}

async function applyPreview(previewId: string) {
  const answer = await writeCore("reflowSendQueue", {}, { mode: "apply", preview_id: previewId });
  if (answer.mode !== "apply") throw new Error("The core did not answer that it applied Reflow.");
  return answer;
}

/** The core was too busy to take the request, so it did nothing. Its other 5xx can hide an Apply. */
const notTaken = (error: Error) =>
  error instanceof CoreError &&
  (error.type === "urn:print-partner:problem:overloaded" ||
    (error.problem && error.code === "transaction_unavailable"));

/**
 * The core applies a preview once, and a browser sends a request again by itself when a kept
 * connection drops. A 404 can answer that second one, whether its body arrived whole or not.
 */
const previewGone = (error: Error) => error instanceof CoreError && error.status === 404;

const mayHaveMoved = (error: Error) =>
  previewGone(error) || (resendable(error) && !notTaken(error));

const applyProblem = (error: Error) => {
  if (previewGone(error)) return PREVIEW_GONE;
  if (error instanceof CoreError && error.code === "queue_changed") return QUEUE_CHANGED;
  return mayHaveMoved(error)
    ? `The core's answer did not arrive, so the plates may have moved. Check the queue before you try again. ${reason(error)}`
    : `Nothing moved: ${reason(error)}`;
};

/** "364 g recorded, 1 plate has no weight": a missing value is counted, never taken as zero. */
function total(values: (number | null)[], words: (sum: number) => string, missing: string) {
  const known = values.filter((value) => value !== null);
  const unknown = values.length - known.length;
  if (known.length === 0) return `${missing} not recorded`;
  const sum = words(known.reduce((a, b) => a + b, 0));
  return unknown === 0 ? sum : `${sum} (${plural(unknown, "plate")} with no ${missing})`;
}

function movesSummary(moves: readonly Move[], blocks: ReadonlyMap<string, Block> | null) {
  const targets = new Set(moves.map((move) => move.to_printer_id)).size;
  const head = `Moves ${plural(moves.length, "plate")} to ${plural(targets, "printer")}`;
  if (!blocks) return `${head}.`;
  const facts = moves.map((move) => blocks.get(move.item_id));
  const grams = total(
    facts.map((block) => block?.grams ?? null),
    (sum) => `${sum} g`,
    "weight",
  );
  const time = total(
    facts.map((block) => block?.estimated_duration_seconds || null),
    durationText,
    "print time",
  );
  return `${head}: ${grams}, ${time}.`;
}

function buildName(plate: Move | Skip, block: Block | undefined) {
  if (plate.build_id === null) return "No Build";
  return block?.build_name?.trim() || `Build #${plate.build_id}`;
}

function Plan({ preview, printers }: { preview: Preview; printers: Printers }) {
  const schedule = useQuery({ ...scheduleQuery, refetchOnMount: "always" });
  // Only a schedule read for this preview: an older one can show plates where they no longer are.
  const view = schedule.isFetchedAfterMount && !schedule.isError ? schedule.data : undefined;
  // A new plan, then its print times, move the buttons: the next press may be aimed at what was
  // there, so it must not apply a plan nobody has read.
  const timed = view !== undefined;
  useLayoutEffect(endPress, [timed, schedule.isError]);
  const { moves, skipped } = preview;
  // The schedule was read for this preview, so its names match the reasons. The page's can be older.
  const names = new Map(printers.map(({ id, name }) => [id, name]));
  view?.printers.forEach((p) => names.set(p.printer_id, p.printer_name));
  const nameOf = (id: string) => names.get(id) ?? id;
  const blocks =
    view && new Map(view.printers.flatMap((p) => p.blocks.map((block) => [block.id, block])));
  const details = (plate: Move | Skip) => {
    const block = blocks?.get(plate.item_id);
    return [
      buildName(plate, block),
      block?.estimated_duration_seconds ? durationText(block.estimated_duration_seconds) : null,
      block && block.grams !== null ? `${block.grams} g` : null,
    ]
      .filter(Boolean)
      .join(", ");
  };
  return (
    <>
      <p>
        <strong>
          {moves.length > 0
            ? movesSummary(moves, blocks ?? null)
            : skipped.length > 0
              ? "No plate can move now."
              : "Nothing to move: no queued plate is waiting on a busy or offline printer."}
        </strong>{" "}
        {moves.length > 0 && "Nothing moves until you apply, and one Undo puts every plate back. "}
        Reflow never sends a file to a printer.
      </p>
      {moves.length > 0 && (
        <section aria-label="Plates that move">
          <h3>Moves</h3>
          <ul className="pp-reflow-plates">
            {moves.map((move) => (
              <li key={move.item_id}>
                <span>
                  <strong>{move.filename}</strong> ({details(move)}) from{" "}
                  {nameOf(move.from_printer_id)} to <strong>{nameOf(move.to_printer_id)}</strong>
                </span>
                <span className="pp-reflow-why">{move.reason}</span>
              </li>
            ))}
          </ul>
        </section>
      )}
      {skipped.length > 0 && (
        <section aria-label="Plates that stay">
          <h3>Stays: {plural(skipped.length, "plate")}</h3>
          <ul className="pp-reflow-plates">
            {skipped.map((skip) => (
              <li key={skip.item_id}>
                <span>
                  <strong>{skip.filename}</strong> ({details(skip)}): {SKIP_WORDS[skip.reason_code]}
                </span>
                <span className="pp-reflow-why">{skip.reason}</span>
              </li>
            ))}
          </ul>
        </section>
      )}
      {moves.length > 0 && !view && !schedule.isError && <p role="status">Reading print times…</p>}
      {moves.length > 0 && schedule.isError && (
        <p className="pp-muted">Could not read print times: {reason(schedule.error)}</p>
      )}
    </>
  );
}

/** Why Apply is off: what the last request came to, with a new preview, or the plan's own reason. */
function WhyNoApply({
  id,
  problem,
  off,
  onAgain,
}: {
  id: string;
  problem: string | null;
  off: string | null;
  onAgain: () => void;
}) {
  if (!problem)
    return (
      off && (
        <p id={id} className="pp-mutation-reason">
          {off}
        </p>
      )
    );
  return (
    <>
      <p id={id} role="alert">
        {problem}
      </p>
      <p>
        <button type="button" className="pp-button" {...oncePerPress(onAgain)}>
          Preview again
        </button>
      </p>
    </>
  );
}

function ReflowDialog({ printers, onClose }: { printers: Printers; onClose: () => void }) {
  const queryClient = useQueryClient();
  const recordUndo = useRecordUndo();
  const offline = useConnection() === "offline";
  const why = useId();
  const keep = useRef<HTMLButtonElement>(null);
  // Reflow opens on the choice that changes nothing, before the preview has loaded.
  useEffect(() => keep.current?.focus(), []);
  const preview = useMutation({ mutationFn: readPreview });
  const { mutate: ask } = preview;
  const asked = useRef(false);
  useEffect(() => {
    if (asked.current) return;
    asked.current = true;
    ask();
  }, [ask]);
  const setOutcome = (outcome: Outcome) =>
    queryClient.setQueryData<Outcome>(outcomeQuery.queryKey, outcome);
  // The outcome shows at once; it never waits for the queue to be read again.
  const apply = useMutation({
    mutationKey: APPLY,
    mutationFn: applyPreview,
    onMutate: () => {
      setOutcome(null);
      return { pressed: when.format(new Date()), after: lastWriteId(queryClient) };
    },
    onSuccess: (receipt) => {
      const summary = `Reflow moved ${plural(receipt.moves.length, "plate")}`;
      const recorded = recordUndo("reflow", receipt, summary);
      setOutcome({
        moved: `${summary}.${recorded?.step ? " Undo with Ctrl+Z." : ""}`,
        write: recorded?.id ?? lastWriteId(queryClient),
      });
      onClose();
      void rereadQueue(queryClient);
    },
    onError: (error, _previewId, press) => {
      setOutcome({ failed: `Reflow, ${press?.pressed}: ${applyProblem(error)}` });
      // The change before this one may no longer be the last.
      if (press && mayHaveMoved(error)) forgetUndo(queryClient, press.after);
      void rereadQueue(queryClient);
    },
  });
  const again = () => {
    endPress();
    apply.reset();
    keep.current?.focus();
    ask();
  };
  const plan = preview.data;
  const nothing = plan?.moves.length === 0 ? "There is nothing to apply." : null;
  const off = plan && offline ? OFFLINE_REASON : nothing;
  const problem = preview.isError
    ? `Could not preview Reflow: ${reason(preview.error)}`
    : apply.isError
      ? applyProblem(apply.error)
      : null;
  const ready = plan && plan.moves.length > 0 && !offline && !apply.isPending && !problem;
  return (
    <Dialog title="Reflow the queue" onClose={onClose} className="pp-reflow">
      {plan ? (
        <Plan preview={plan} printers={printers} />
      ) : (
        !problem && (
          <p id={why} role="status">
            Checking which queued plates can move…
          </p>
        )
      )}
      {/* Beside the choices, which stay in view: a long plan would hide the outcome above it. */}
      <div className="pp-reflow-foot">
        <WhyNoApply id={why} problem={problem} off={off} onAgain={again} />
        <div className="pp-dialog-actions">
          <button ref={keep} type="button" className="pp-button" {...oncePerPress(onClose)}>
            {apply.isPending ? "Close" : "Keep the plan"}
          </button>
          <button
            type="button"
            className="pp-button pp-button-primary"
            aria-disabled={!ready || undefined}
            aria-describedby={problem || off || !plan ? why : undefined}
            {...oncePerPress(() => ready && apply.mutate(plan.preview_id))}
          >
            {apply.isPending ? "Applying…" : "Apply reflow"}
          </button>
        </div>
      </div>
    </Dialog>
  );
}

/**
 * Reflow for the send queue: a button, and `F` while it is mounted. Both open a preview of
 * which queued plates would leave a busy or offline printer. Apply moves them all or none and
 * becomes the queue's one Undo step. Mount it beside `QueueUndoBar`, which shows that step.
 */
export function ReflowControl({ printers }: { printers: Printers }) {
  const offline = useConnection() === "offline";
  const reasonId = useId();
  const [open, setOpen] = useState(false);
  const [said, say] = useAnnouncer();
  const lastId = useLastWriteId();
  // One Apply at a time, on Farm and Today together: each previews the queue the last one left.
  const applying = useIsMutating({ mutationKey: APPLY }) > 0;
  const off = offline ? OFFLINE_REASON : applying ? APPLYING : null;
  // Why the last press opened nothing, said for as long as it is so.
  const [refused, setRefused] = useState<string | null>(null);
  if (refused && refused !== off) setRefused(null);
  const button = useRef<HTMLButtonElement>(null);
  /** What had focus when the dialog opened, and takes it back, until the user goes elsewhere. */
  const opener = useRef<Element | null>(null);
  const start = () => {
    if (off) {
      setRefused(off);
      return say(off);
    }
    opener.current = document.activeElement;
    setOpen(true);
  };
  useEffect(() => {
    const from = opener.current;
    if (open || !from) return;
    const lost = document.activeElement === document.body;
    // Apply can take away what had focus: an Undo, the last outcome, or a row that a filter hides.
    if (lost && !from.isConnected) button.current?.focus();
    if (!from.isConnected || !(lost || document.activeElement === from)) opener.current = null;
  });
  useScreenKey("f", start);
  const singleKeys = use(SingleKeys);
  const queryClient = useQueryClient();
  const outcome = useQuery(outcomeQuery).data;
  const dismiss = () => {
    queryClient.setQueryData(outcomeQuery.queryKey, null);
    button.current?.focus();
  };
  return (
    <div className="pp-reflow-control">
      <button
        ref={button}
        type="button"
        className="pp-button"
        aria-haspopup="dialog"
        aria-keyshortcuts={singleKeys ? "F" : undefined}
        aria-disabled={off ? true : undefined}
        aria-describedby={off ? reasonId : undefined}
        onClick={start}
      >
        Reflow the queue…
      </button>
      {off && (
        <span id={reasonId} className="pp-mutation-reason">
          {off}
        </span>
      )}
      {outcome && "failed" in outcome && (
        <div className="pp-reflow-outcome">
          <p role="alert">{outcome.failed}</p>
          <button type="button" className="pp-button" {...oncePerPress(dismiss)}>
            Dismiss
          </button>
        </div>
      )}
      <p role="status" aria-live="polite" className="pp-visually-hidden">
        {refused && said}
        {outcome && "moved" in outcome && outcome.write === lastId && (
          <span key={outcome.write}>{outcome.moved}</span>
        )}
      </p>
      {open && <ReflowDialog printers={printers} onClose={() => setOpen(false)} />}
    </div>
  );
}
