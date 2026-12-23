import type { DraftHeaderView, DraftWorkspace } from "@print-partner/rust-client";
import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useEffect, useId, useRef, useState, type ReactNode } from "react";
import { CoreError, RedirectedWrite } from "../core/client";
import { NotSentError, writeCore } from "../core/rust";
import { isAutoRetryableResend, newKey, resendable } from "../core/writes";
import { useConnection } from "../frame/connection";
import { plural } from "../today/beds";
import {
  conflictOptions,
  conflictQuestion,
  refusalText,
  unitConflicts,
  type PlanData,
  type UnitConflict,
  type UnitDecision,
} from "./plan";

export const planKey = (id: number) => ["core", "plan", id] as const;

/** The Plan with a saved draft's new state, unless another draft is open by now. */
export const withWorkspace = (workspace: DraftWorkspace) => (data: PlanData | undefined) =>
  data?.draft?.workspace.draft.draft_id === workspace.draft.draft_id
    ? { ...data, draft: { ...data.draft, workspace } }
    : data;

/**
 * The same for a header saved while the Plan was `from`, unless a newer one was read: a resend
 * repeats its first answer.
 */
export const withHeader =
  ({ draft_id, draft: header }: DraftHeaderView, from: PlanData | undefined) =>
  (data: PlanData | undefined) => {
    if (!data || !header) return data;
    if (!data.draft) {
      const starts = from?.draft === null && from.base?.revision_id === data.base?.revision_id;
      return starts ? { ...data, started: header.header } : data;
    }
    const { workspace, header: before } = data.draft;
    if (workspace.draft.draft_id !== draft_id) return data;
    if (before && before.header_version > header.header_version) return data;
    return { ...data, draft: { workspace, header } };
  };

export const shouldRetryReconcile = (failures: number, error: Error) =>
  !(error instanceof RedirectedWrite) && failures < 2 && isAutoRetryableResend(error);

/** One send of a draft's match. */
interface Match {
  decisions: UnitDecision[];
  key: string;
  draftId: number;
}

/**
 * Saves and selects the draft's Required-unit reconciliation: the core's automatic one
 * (no decisions), or the user's decisions. It shares the draft writes' scope, so it runs
 * after any save still queued, and its body names the snapshot the last write left. A
 * lost send is resent with the same key and body; so is the next send of the same
 * decisions after an unconfirmed outcome, and the core replays the first answer.
 */
function useReconcile(id: number, draftId: number) {
  const client = useQueryClient();
  // The key of a send whose outcome is not known yet, and the draft and decisions it carried.
  const unsure = useRef<{ key: string; decisions: string } | null>(null);
  // Each key's expected snapshot, read when it first runs, so a resend repeats its body.
  const digests = useRef(new Map<string, string>());
  const forget = (key: string) => {
    unsure.current = null;
    digests.current.delete(key);
  };
  const mutation = useMutation({
    scope: { id: `plan-draft-${id}` },
    mutationKey: ["core", "plan-reconcile", id],
    // It names its draft: a retry can run after another draft replaced this one on screen.
    mutationFn: ({ decisions, key, draftId }: Match) => {
      let digest = digests.current.get(key);
      if (!digest) {
        const open = client.getQueryData<PlanData>(planKey(id))?.draft?.workspace.draft;
        if (open?.draft_id !== draftId)
          throw new NotSentError("Another draft is open now. Nothing was matched.");
        digest = open.snapshot_digest;
        digests.current.set(key, digest);
      }
      return writeCore(
        "reconcileDraft",
        { id, draft_id: draftId },
        { decisions, expected_snapshot_digest: digest },
        key,
      );
    },
    retry: shouldRetryReconcile,
    // The selection changes the draft's snapshot digest; later writes must name the new one.
    // A Plan read still in flight began before the match, so it must not land over it.
    onSuccess: async (workspace: DraftWorkspace, { key }) => {
      forget(key);
      await client.cancelQueries({ queryKey: planKey(id) });
      client.setQueryData(planKey(id), withWorkspace(workspace));
    },
    onError: (error, { key }) => {
      if (resendable(error)) return;
      forget(key);
      void client.invalidateQueries({ queryKey: planKey(id) });
    },
  });
  const send = (decisions: UnitDecision[], onSaved: (workspace: DraftWorkspace) => void) => {
    const text = JSON.stringify([draftId, decisions]);
    const key = unsure.current?.decisions === text ? unsure.current.key : newKey();
    unsure.current = { key, decisions: text };
    mutation.mutate({ decisions, key, draftId }, { onSuccess: onSaved });
  };
  return { mutation, send };
}

/** Why the step's send is off, or null when it can run. */
function stepBlocked({
  offline,
  saving,
  checking,
  missing,
}: {
  offline: boolean;
  saving: boolean;
  checking: boolean;
  missing: number;
}): string | null {
  if (offline) return "Offline, so nothing can be saved.";
  if (saving) return "Saving the match.";
  if (checking) return "Checking what Accept would change.";
  if (missing > 0) return `Choose for ${plural(missing, "more Part")} first.`;
  return null;
}

/** A decision's identity, independent of key order. */
const decisionKey = (decision: UnitDecision) =>
  `${decision.kind}:${decision.target_draft_part_id}:${predecessorOf(decision) ?? ""}`;

const predecessorOf = (decision: UnitDecision) =>
  "predecessor_revision_part_id" in decision ? decision.predecessor_revision_part_id : null;

/**
 * One conflict: its question and a radio choice per decision. Two Parts cannot keep the
 * same printed units, so a predecessor another Part was given is off here.
 */
function ConflictChoice({
  workspace,
  conflict,
  chosen,
  onChoose,
}: {
  workspace: DraftWorkspace;
  conflict: UnitConflict;
  chosen: ReadonlyMap<number, UnitDecision>;
  onChoose: (decision: UnitDecision) => void;
}) {
  const options = conflictOptions(workspace, conflict);
  const target = conflict.target_draft_part_id;
  const question = conflictQuestion(workspace, conflict);
  if (options.length === 0) return <p className="pp-reconcile-note">{question}</p>;
  const taken = new Set(
    [...chosen].filter(([t]) => t !== target).map(([, decision]) => predecessorOf(decision)),
  );
  const picked = chosen.get(target);
  const current = picked ? decisionKey(picked) : null;
  return (
    <fieldset className="pp-reconcile-choice">
      <legend>{question}</legend>
      {options.map(({ label, decision }, index) => {
        const predecessor = predecessorOf(decision);
        const disabled = predecessor !== null && taken.has(predecessor);
        return (
          <label key={index}>
            <input
              type="radio"
              name={`reconcile-${target}`}
              checked={current === decisionKey(decision)}
              disabled={disabled}
              onChange={() => onChoose(decision)}
            />
            {label}
            {disabled && " Another Part keeps these."}
          </label>
        );
      })}
    </fieldset>
  );
}

type Reconcile = ReturnType<typeof useReconcile>;

/**
 * The step the Accept gate shows when its preview answers `reconciliation_required`: the
 * printed units of the accepted Plan must be matched to this draft's Parts first. With
 * nothing for the user to decide, it sends the core's automatic match once on its own;
 * with conflicts, it asks each in plain words and sends the answers. Either way the gate
 * previews again only after the core saved the match.
 */
function ReconcileStep({
  workspace,
  reconcile,
  sent,
  replaced,
  checking,
  headingRef,
  onSend,
}: {
  workspace: DraftWorkspace;
  reconcile: Reconcile["mutation"];
  /** Whether a match was already sent from this gate. */
  sent: boolean;
  /** Whether another draft took the place of the one the gate was opened for. */
  replaced: boolean;
  headingRef: (node: HTMLHeadingElement | null) => void;
  /** Whether the gate is previewing again after a match. */
  checking: boolean;
  onSend: (decisions: UnitDecision[]) => void;
}) {
  const offline = useConnection() === "offline";
  const headingId = useId();
  const reasonId = useId();
  const conflicts = unitConflicts(workspace);
  const [picked, setPicked] = useState<ReadonlyMap<number, UnitDecision>>(new Map());
  // A pick counts only while it is still one of its Part's current options: when a conflict
  // comes back with another kind or other candidates, the old answer is dropped and the
  // Part needs a fresh one, so Save never sends a choice the user cannot see.
  const chosen = new Map(
    [...picked].filter(([target, decision]) => {
      const conflict = conflicts.find((c) => c.target_draft_part_id === target);
      return (
        conflict !== undefined &&
        conflictOptions(workspace, conflict).some(
          (option) => decisionKey(option.decision) === decisionKey(decision),
        )
      );
    }),
  );
  const automatic = conflicts.length === 0;
  // A draft with nothing to decide is matched without asking, once per gate and only before
  // any other send, so the user's answers are never replaced. If the core still asks after
  // that, the user sends it again, so a core that keeps refusing is never written in a loop.
  // Opening the gate asked for its own draft only, so the user also sends it for another.
  const sentOnce = useRef(false);
  useEffect(() => {
    if (!automatic || sent || replaced || offline || sentOnce.current || reconcile.isPending)
      return;
    sentOnce.current = true;
    onSend([]);
  }, [automatic, sent, replaced, offline, reconcile.isPending, onSend]);

  const decidable = conflicts.filter((c) => conflictOptions(workspace, c).length > 0);
  const blocked = stepBlocked({
    offline,
    saving: reconcile.isPending,
    checking,
    missing: decidable.filter((c) => !chosen.has(c.target_draft_part_id)).length,
  });
  return (
    <section aria-labelledby={headingId} className="pp-gate-section pp-reconcile">
      <h3 id={headingId} ref={headingRef} tabIndex={-1}>
        Match printed units
      </h3>
      <p>
        Before Accept, the units already printed for the accepted Plan are matched to this draft's
        Parts, so finished prints stay counted. Nothing on the Build changes until you accept.
      </p>
      {automatic ? (
        <>
          {reconcile.isPending && <p role="status">Matching printed units to this draft.</p>}
          {sent && !checking && !reconcile.isPending && !reconcile.isError && (
            <p>The core still asks for the printed units to be matched. Match them again.</p>
          )}
        </>
      ) : (
        conflicts.map((conflict) => (
          <ConflictChoice
            key={`${conflict.kind}-${conflict.target_draft_part_id}`}
            workspace={workspace}
            conflict={conflict}
            chosen={chosen}
            onChoose={(decision) =>
              setPicked(new Map(picked).set(conflict.target_draft_part_id, decision))
            }
          />
        ))
      )}
      {reconcile.isError && (
        <p role="alert" className="pp-field-error">
          {resendable(reconcile.error) ? "Match not confirmed: " : "Not matched: "}
          {refusalText(reconcile.error, "match")}
        </p>
      )}
      {/* The automatic match offers its button only once its own send has settled. */}
      {(!automatic ||
        reconcile.isError ||
        ((sent || replaced) && !reconcile.isPending && !checking)) && (
        <div className="pp-dialog-actions">
          <button
            type="button"
            className="pp-button"
            aria-disabled={blocked ? true : undefined}
            aria-describedby={blocked ? reasonId : undefined}
            onClick={() =>
              !blocked &&
              onSend(
                decidable
                  .map((c) => chosen.get(c.target_draft_part_id))
                  .filter((d): d is UnitDecision => d !== undefined),
              )
            }
          >
            {automatic
              ? "Match printed units"
              : decidable.length === 0
                ? "Start the match over"
                : "Save these choices"}
          </button>
          {blocked && (
            <span id={reasonId} className="pp-mutation-reason">
              {blocked}
            </span>
          )}
        </div>
      )}
    </section>
  );
}

/**
 * The Accept gate's match step. Accept previews only a draft whose printed units are
 * matched; until then the gate shows this step instead of the refusal, and Accept stays
 * off. After a match is saved the gate previews again, and once that preview loads,
 * focus moves to what the match did.
 */
export function useMatchStep({
  id,
  openedFor,
  workspace,
  preview,
  onMatched,
}: {
  id: number;
  /** The draft the user opened the gate for. */
  openedFor: number;
  workspace: DraftWorkspace;
  preview: {
    error: Error | null;
    isError: boolean;
    isFetching: boolean;
    refetch: () => Promise<unknown>;
  };
  onMatched: () => void;
}): { needed: boolean; step: ReactNode; done: ReactNode } {
  const draftId = workspace.draft.draft_id;
  const reconcile = useReconcile(id, draftId);
  const [sent, setSent] = useState(false);
  const [matched, setMatched] = useState(false);
  // Where focus goes once the answer is on screen: the summary, or the step's questions.
  const focusNext = useRef<"done" | "step" | null>(null);
  const focusOn = (target: "done" | "step") => (node: HTMLElement | null) => {
    if (!node || focusNext.current !== target) return;
    focusNext.current = null;
    node.focus();
  };
  const needed =
    preview.error instanceof CoreError && preview.error.code === "reconciliation_required";
  const send = (decisions: UnitDecision[]) => {
    setSent(true);
    reconcile.send(decisions, (saved) => {
      if (unitConflicts(saved).length > 0) {
        focusNext.current = "step";
        return;
      }
      setMatched(true);
      focusNext.current = "done";
      onMatched();
      void preview.refetch();
    });
  };
  const summary = workspace.reconciliation.kind === "ready" ? workspace.reconciliation : null;
  return {
    needed,
    step: needed && (
      <ReconcileStep
        workspace={workspace}
        reconcile={reconcile.mutation}
        sent={sent}
        replaced={draftId !== openedFor}
        checking={preview.isFetching}
        headingRef={focusOn("step")}
        onSend={send}
      />
    ),
    done: matched && summary && (
      <p ref={focusOn("done")} tabIndex={-1} role="status" className="pp-reconcile-done">
        Printed units matched: {plural(summary.reused_units, "unit")} kept,{" "}
        {plural(summary.new_units, "new unit")}, {plural(summary.surplus_units, "unit")} no longer
        needed.
      </p>
    ),
  };
}
