import type { ReflowResult, ScheduleView } from "@print-partner/rust-client";
import { useIsMutating, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { use, useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { CoreError } from "../core/client";
import { readCore, writeCore } from "../core/rust";
import { newKey, reason, resendable } from "../core/writes";
import { OFFLINE_REASON, useConnection } from "../frame/connection";
import { Dialog } from "../frame/Dialog";
import { endPress } from "../frame/press";
import { SingleKeys, useScreenKey } from "../frame/useShortcuts";
import { durationText, plural } from "./plate";
import { ReflowStrip } from "./ReflowStrip";
import {
  doubtUndo,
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
/** A preview, and the schedule read after it, or why that could not be read. */
type Proposed = { preview: Preview; schedule: ScheduleView | Error };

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
const TOO_BUSY =
  "The core was too busy to answer, so check the queue. Preview again to see the plan as it is now.";

const APPLY = [...QUEUE_CHANGE, "reflow"] as const;
const APPLYING = "A Reflow is still being applied. What came of it will show here.";

/**
 * What came of the last Apply. It outlives the dialog and the screen, which can go before the
 * answer. `failed` says when Apply was pressed, so it stays true, and shows until the user
 * dismisses it or applies again. `moved` is for screen readers, until `write` is no longer the
 * last queue write: the queue's Undo step shows the rest. `reread` once the queue was read again,
 * which can take a while after the user has dismissed it. Each has its own `id`.
 */
type Outcome =
  | (({ failed: string; dismissed?: true } | { moved: string; write: number }) & {
      id: string;
      reread?: true;
    })
  | null;
type News = { failed: string } | { moved: string; write: number };
const outcomeQuery = {
  queryKey: ["ui", "reflow-outcome"] as const,
  queryFn: (): Outcome => null,
  initialData: null as Outcome,
  staleTime: Infinity,
  gcTime: Infinity,
};
const when = new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "short" });

/**
 * The schedule has the names and print times that belong to this preview. What the page or an
 * earlier read holds can be older: a printer renamed since, or a plate where it no longer is.
 */
async function readPlan(): Promise<Proposed> {
  const preview = await writeCore("reflowSendQueue", {}, { mode: "preview" });
  if (preview.mode !== "preview") throw new Error("The core did not answer with a preview.");
  const schedule = await readCore("readSchedule", {}).catch((error: unknown) =>
    error instanceof Error ? error : new Error(String(error)),
  );
  return { preview, schedule };
}

async function applyPreview(previewId: string) {
  const answer = await writeCore("reflowSendQueue", {}, { mode: "apply", preview_id: previewId });
  if (answer.mode !== "apply") throw new Error("The core did not answer that it applied Reflow.");
  return answer;
}

/**
 * A browser sends a request again by itself when a kept connection drops, so a refusal can answer
 * the second try of an Apply that is done. The core applies a preview once, so its 404 can, whether
 * the body arrived whole or not. When it is too busy it did nothing with that try. After either,
 * no try is still under way, so the queue's version tells whether one moved the plates.
 */
const previewGone = (error: Error) => error instanceof CoreError && error.status === 404;
const tooBusy = (error: Error) =>
  error instanceof CoreError && error.type === "urn:print-partner:problem:overloaded";

const mayHaveMoved = (error: Error) => previewGone(error) || resendable(error);

const applyProblem = (error: Error) => {
  if (previewGone(error)) return PREVIEW_GONE;
  if (tooBusy(error)) return TOO_BUSY;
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

function Plan({ preview: { moves, skipped }, schedule }: Proposed) {
  // A new plan moves the buttons: the next press may be aimed at what was there, so it must not
  // apply a plan nobody has read.
  useLayoutEffect(endPress, []);
  const view = schedule instanceof Error ? null : schedule;
  const names = new Map(view?.printers.map((p) => [p.printer_id, p.printer_name]));
  // The page shows any run of spaces as one.
  const shown = (name: string) => name.trim().replace(/\s+/g, " ");
  const shared = [...names.values()].map(shown).filter((name, i, all) => all.indexOf(name) !== i);
  const nameOf = (id: string) => {
    const name = names.get(id);
    if (name === undefined) return `printer ${id}`;
    // The core takes two printers of one name, and the user must know which gets the plate.
    return shared.includes(shown(name)) ? `${name} (printer ${id})` : name;
  };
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
            ? movesSummary(moves, blocks)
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
      {moves.length > 0 && view && <ReflowStrip moves={moves} schedule={view} nameOf={nameOf} />}
      {moves.length + skipped.length > 0 && schedule instanceof Error && (
        <p className="pp-muted">Could not read printer names and print times: {reason(schedule)}</p>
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

function ReflowDialog({ onClose }: { onClose: () => void }) {
  const queryClient = useQueryClient();
  const recordUndo = useRecordUndo();
  const offline = useConnection() === "offline";
  const why = useId();
  const keep = useRef<HTMLButtonElement>(null);
  // Reflow opens on the choice that changes nothing, before the preview has loaded.
  useEffect(() => keep.current?.focus(), []);
  const preview = useMutation({ mutationFn: readPlan });
  const { mutate: ask } = preview;
  const asked = useRef(false);
  useEffect(() => {
    if (asked.current) return;
    asked.current = true;
    ask();
  }, [ask]);
  /** Shows the outcome at once, then reads the queue again, which may take away focused rows. */
  const settle = async (news: News) => {
    const id = newKey();
    queryClient.setQueryData<Outcome>(outcomeQuery.queryKey, (): Outcome => ({ ...news, id }));
    await rereadQueue(queryClient);
    queryClient.setQueryData<Outcome>(outcomeQuery.queryKey, (now) =>
      now?.id === id ? { ...now, reread: true } : now,
    );
  };
  const apply = useMutation({
    mutationKey: APPLY,
    mutationFn: applyPreview,
    onMutate: () => {
      queryClient.setQueryData<Outcome>(outcomeQuery.queryKey, null);
      return { pressed: when.format(new Date()), after: lastWriteId(queryClient) };
    },
    onSuccess: (receipt) => {
      const summary = `Reflow moved ${plural(receipt.moves.length, "plate")}`;
      const recorded = recordUndo("reflow", receipt, summary);
      void settle({
        moved: `${summary}.${recorded?.step ? " Undo with Ctrl+Z." : ""}`,
        write: recorded?.id ?? lastWriteId(queryClient),
      });
      onClose();
    },
    onError: (error, _previewId, press) => {
      // The change before this one may no longer be the last.
      if (press && (previewGone(error) || tooBusy(error))) {
        void doubtUndo(queryClient, press.after);
      } else if (press && mayHaveMoved(error)) forgetUndo(queryClient, press.after);
      void settle({ failed: `Reflow, ${press?.pressed}: ${applyProblem(error)}` });
    },
  });
  const again = () => {
    endPress();
    apply.reset();
    keep.current?.focus();
    ask();
  };
  const plan = preview.data?.preview;
  const nothing = plan?.moves.length === 0 ? "There is nothing to apply." : null;
  const off = plan && offline ? OFFLINE_REASON : nothing;
  const problem = preview.isError
    ? `Could not preview Reflow: ${reason(preview.error)}`
    : apply.isError
      ? applyProblem(apply.error)
      : null;
  const ready = plan && plan.moves.length > 0 && !offline && !apply.isPending && !problem;
  // Enter and a click can both arrive before the page shows that Apply is on its way.
  const applied = useRef<string>(undefined);
  const applyOnce = () => {
    if (!ready || applied.current === plan.preview_id) return;
    applied.current = plan.preview_id;
    apply.mutate(plan.preview_id);
  };
  return (
    <Dialog title="Reflow the queue" onClose={onClose} className="pp-reflow">
      {preview.data ? (
        <Plan {...preview.data} />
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
            {...oncePerPress(applyOnce)}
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
export function ReflowControl() {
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
  /** What had focus when the dialog opened, or has had it since, until the queue is read again. */
  const opener = useRef<EventTarget | null>(null);
  const start = () => {
    if (off) {
      setRefused(off);
      return say(off);
    }
    opener.current = document.activeElement;
    setOpen(true);
  };
  useScreenKey("f", start);
  const singleKeys = use(SingleKeys);
  const queryClient = useQueryClient();
  const outcome = useQuery(outcomeQuery).data;
  const settling = !open && (applying || (outcome !== null && !outcome.reread));
  useEffect(() => {
    if (!settling) return;
    const follow = ({ target }: FocusEvent) => (opener.current = target);
    document.addEventListener("focusin", follow);
    return () => document.removeEventListener("focusin", follow);
  }, [settling]);
  useEffect(() => {
    const from = opener.current;
    if (open || !(from instanceof Element)) return;
    const lost = document.activeElement === document.body;
    // Apply can take away what had focus: an Undo, the last outcome, or a row that a filter hides.
    if (lost && !from.isConnected) button.current?.focus();
    if (settling) return;
    if (!from.isConnected || !(lost || document.activeElement === from)) opener.current = null;
  });
  const dismiss = () => {
    queryClient.setQueryData<Outcome>(outcomeQuery.queryKey, (now) =>
      now && "failed" in now ? { ...now, dismissed: true } : now,
    );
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
      {outcome && "failed" in outcome && !outcome.dismissed && (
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
      {open && <ReflowDialog onClose={() => setOpen(false)} />}
    </div>
  );
}
