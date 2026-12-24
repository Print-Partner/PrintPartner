import type { DraftAcceptPreview, ExperimentCopy } from "@print-partner/rust-client";
import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useId, useState, type ReactNode } from "react";
import { Link } from "react-router";
import { buildsQuery } from "../core/builds";
import { CoreError } from "../core/client";
import { reread } from "../core/reread";
import { writeCore } from "../core/rust";
import { resendable } from "../core/writes";
import { OFFLINE_REASON, useConnection } from "../frame/connection";
import { NextStep } from "../frame/SignedOutBanner";
import { refusalText } from "./plan";

/** A Build that holds the order a draft proposes. */
export interface OrderHolder {
  profileId: number;
  name: string;
}

/** The holding Builds a `duplicate_order` refusal names with their IDs, or none. */
function refusedHolders(error: Error | null): OrderHolder[] {
  if (!(error instanceof CoreError) || error.code !== "duplicate_order") return [];
  return error.conflictingBuilds.flatMap(({ name, profileId }) =>
    profileId === null ? [] : [{ profileId, name }],
  );
}

function previewedHolders(preview: DraftAcceptPreview): OrderHolder[] {
  if (preview.kind !== "changed") return [];
  return preview.changes.duplicate_orders.map((d) => ({ profileId: d.profile_id, name: d.name }));
}

/**
 * The Builds that hold the draft's order, from the last answer that told. A preview that fails
 * for another reason does not, so the option stays, with the name typed in it.
 */
export function useHolders(preview: DraftAcceptPreview | undefined, error: Error | null) {
  const answer = preview ?? (refusedHolders(error).length > 0 ? error : null);
  const [last, setLast] = useState(answer);
  if (answer && answer !== last) setLast(answer);
  const told = answer ?? last;
  if (!told) return [];
  return told instanceof Error ? refusedHolders(told) : previewedHolders(told);
}

/** Rust's Build name limit (`BuildName::parse`), in Unicode code points after trimming. */
const NAME_MAX = 4096;
const SUFFIX = " experiment";
const codePoints = (text: string) => Array.from(text);

/** `<parent> experiment`, with the parent shortened so the whole name fits `NAME_MAX`. */
const defaultName = (parent: string) =>
  codePoints(parent)
    .slice(0, NAME_MAX - SUFFIX.length)
    .join("") + SUFFIX;

/** The name to send. The page shows a run of spaces as one, so names that look alike are one name. */
const nameOf = (text: string) => text.trim().replace(/\s+/g, " ");

/** Why Start is off, or null when it can send. `started` is the name of the last experiment. */
function blockedReason(
  offline: boolean,
  name: string,
  pending: boolean,
  started: string | undefined,
): string | null {
  if (offline) return OFFLINE_REASON;
  const trimmed = nameOf(name);
  if (!trimmed) return "An experiment needs a name.";
  if (codePoints(trimmed).length > NAME_MAX) {
    return `An experiment name can have at most ${NAME_MAX.toLocaleString("en-US")} characters.`;
  }
  if (pending) return "Starting the experiment.";
  return trimmed === started ? "Change the name to start another experiment." : null;
}

/**
 * Duplication takes no idempotency key, so an unknown outcome is never resent by itself. The
 * user may press again: the core gives no two Builds one name, so the same name makes no second
 * experiment. A taken name may be an earlier try's, also one this gate no longer knows of. The
 * text says which name it means, since the field may hold another by now.
 */
function failureText(error: Error, sent: string): ReactNode {
  if (resendable(error))
    return (
      <>
        The core could not confirm the experiment {sent}.{" "}
        <NextStep
          here="You can start it again: with that same name it cannot make a second one."
          later="look for it in the Builds list before you start it again."
        />
      </>
    );
  return error instanceof CoreError && error.code === "duplicate_build_name"
    ? `A Build named ${sent} already exists. If you started this experiment before, look for it in the Builds list. Otherwise choose another name.`
    : refusalText(error);
}

/**
 * The experiment option beside a held order: a detached copy of a holding Build, made with
 * `POST /api/v2/plans/{id}/duplicate`. The copy takes no order number, and the holder's
 * Accepted Plan as a draft when it has one; `draft_id` is null when it has none. This draft
 * and the holding Build stay as they are.
 */
export function ExperimentOption({ holders }: { holders: readonly OrderHolder[] }) {
  const client = useQueryClient();
  const offline = useConnection() === "offline";
  const ids = { parent: useId(), name: useId(), reason: useId() };
  const [parentId, setParentId] = useState(holders[0]?.profileId);
  const parent = holders.find((h) => h.profileId === parentId) ?? holders[0];
  // Null while the name follows the Build. A sent name is kept as well: were that Build renamed,
  // a second press would make a second experiment.
  const [typed, setTyped] = useState<string | null>(null);
  const name = typed ?? (parent ? defaultName(parent.name) : "");
  const create = useMutation({
    mutationFn: (body: { parent: OrderHolder; name: string }) =>
      writeCore("duplicateBuild", { id: body.parent.profileId }, { name: body.name }),
    retry: false,
    onSuccess: () => reread(client, buildsQuery.queryKey),
  });
  if (!parent) return null;
  const start = () => {
    setTyped(name);
    create.mutate({ parent, name: nameOf(name) });
  };
  const copied: ExperimentCopy | undefined = create.data;
  const started = copied && create.variables?.name;
  const blocked = blockedReason(offline, name, create.isPending, started);
  return (
    <div className="pp-experiment">
      <p>
        To try another Plan for this order without taking it, start an experiment from the Build
        that holds it. The experiment has no order number. If that Build has an Accepted Plan, the
        experiment starts with a draft of it; otherwise it starts with no draft.
      </p>
      <div className="pp-fields">
        {holders.length > 1 && (
          <label className="pp-field" htmlFor={ids.parent}>
            <span>Start from</span>
            <select
              id={ids.parent}
              value={parent.profileId}
              onChange={(event) => {
                const next = holders.find((h) => h.profileId === Number(event.target.value));
                if (!next) return;
                if (name === defaultName(parent.name)) setTyped(null);
                setParentId(next.profileId);
              }}
            >
              {holders.map((h) => (
                <option key={h.profileId} value={h.profileId}>
                  {h.name}
                </option>
              ))}
            </select>
          </label>
        )}
        <label className="pp-field" htmlFor={ids.name}>
          <span>Experiment name</span>
          <input
            id={ids.name}
            type="text"
            value={name}
            onChange={(event) => setTyped(event.target.value)}
          />
        </label>
      </div>
      <div className="pp-dialog-actions">
        {/* Another Build has another button, so a key press cannot reach it with the old focus. */}
        <button
          key={parent.profileId}
          type="button"
          className="pp-button"
          aria-disabled={blocked ? true : undefined}
          aria-describedby={blocked ? ids.reason : undefined}
          onClick={() => !blocked && start()}
        >
          Start an experiment from {parent.name}
        </button>
        {blocked && (
          <span id={ids.reason} className="pp-mutation-reason">
            {blocked}
          </span>
        )}
      </div>
      {copied && (
        <p role="status">
          Started {create.variables?.name} as an experiment of {create.variables?.parent.name}.{" "}
          {copied.draft_id === null
            ? `${create.variables?.parent.name} has no Accepted Plan, so the experiment has no draft yet.`
            : `It has a draft of ${create.variables?.parent.name}'s Accepted Plan.`}{" "}
          This draft is unchanged.{" "}
          <Link to={`/builds/${copied.build_id}/plan`}>Open {create.variables?.name}</Link>
        </p>
      )}
      {create.isError && (
        <p role="alert" className="pp-field-error">
          {failureText(create.error, create.variables.name)}
        </p>
      )}
    </div>
  );
}
