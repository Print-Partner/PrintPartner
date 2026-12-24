import { useQueryClient, type QueryClient } from "@tanstack/react-query";
import { useId, useLayoutEffect, useState, useSyncExternalStore } from "react";
import type { PlanData } from "./plan";

/** One value typed in one field. */
interface TypedValue {
  /** The field and the value, as the user is told of them. */
  name: string;
  /** Whether `plan` holds this value, for example because another window saved it. */
  isSavedIn: (plan: PlanData) => boolean;
}

/** The last value typed in one field. */
interface Edit extends TypedValue {
  /** When it was typed or sent. An answer to an older save of the same field says nothing of it. */
  at: number;
  state: "typed" | "sent" | "failed";
  /** The component it was typed in. */
  owner: string;
}

/** One save, and the fields it carries. */
export interface SentEdits {
  at: number;
  owner: string;
  values: Readonly<Record<string, TypedValue>>;
}

/** Edits by field, each as it was at one moment. */
export type SomeEdits = readonly (readonly [string, Edit])[];

/**
 * The edits of one Build's Plan that the core has not saved, one for each field. It outlives the
 * Plan tab, so an edit stays named when its field goes and when its save fails after that.
 */
function createUnsavedEdits() {
  let edits: ReadonlyMap<string, Edit> = new Map();
  let clock = 0;
  const onScreen = new Set<string>();
  /** When each save that failed was sent. */
  const failures = new Set<number>();
  const listeners = new Set<() => void>();
  const change = (alter: (next: Map<string, Edit>) => void) => {
    const next = new Map(edits);
    alter(next);
    edits = next;
    listeners.forEach((listener) => listener());
  };
  /** Whether no field on screen holds the edit, nor a save that may yet go through. */
  const isNote = ({ owner, state }: Edit) => !onScreen.has(owner) && state !== "sent";
  const isNewer = (field: string, at: number) => (edits.get(field)?.at ?? 0) > at;
  return {
    all: () => edits,
    isNote,
    subscribe: (listener: () => void) => {
      listeners.add(listener);
      return () => void listeners.delete(listener);
    },
    type: (owner: string, field: string, value: TypedValue) =>
      change((next) => next.set(field, { ...value, at: ++clock, state: "typed", owner })),
    /** The user left the field with its saved value in it, or the one a save on its way carries. */
    clear: (field: string) => edits.has(field) && change((next) => next.delete(field)),
    send: (owner: string, values: SentEdits["values"]): SentEdits => {
      const at = ++clock;
      change((next) =>
        Object.entries(values).forEach(([field, value]) =>
          next.set(field, { ...value, at, state: "sent", owner }),
        ),
      );
      return { at, owner, values };
    },
    saved: ({ at, values }: SentEdits) =>
      change((next) =>
        Object.keys(values).forEach((field) => !isNewer(field, at) && next.delete(field)),
      ),
    failed: ({ at, owner, values }: SentEdits) => {
      failures.add(at);
      change((next) =>
        Object.entries(values).forEach(
          ([field, value]) =>
            !isNewer(field, at) && next.set(field, { ...value, at, state: "failed", owner }),
        ),
      );
    },
    /** Known before the save settles, which waits until the Plan has been read again. */
    hasFailed: ({ at }: SentEdits) => failures.has(at),
    /** The edits that `plan` holds, which an Accept of it publishes. */
    savedIn: (plan: PlanData): SomeEdits => [...edits].filter(([, edit]) => edit.isSavedIn(plan)),
    /** Lets go of these, except where the user has typed since. */
    published: (some: SomeEdits) =>
      change((next) =>
        some.forEach(([field, edit]) => next.get(field) === edit && next.delete(field)),
      ),
    enter: (owner: string) => void onScreen.add(owner),
    leave: (owner: string) => {
      onScreen.delete(owner);
      // What is a note changed, though no edit did.
      change(() => {});
    },
    dismiss: () =>
      change((next) => edits.forEach((edit, field) => isNote(edit) && next.delete(field))),
  };
}

export type UnsavedEdits = ReturnType<typeof createUnsavedEdits>;

const byClient = new WeakMap<QueryClient, Map<number, UnsavedEdits>>();

export function useUnsavedEdits(id: number): UnsavedEdits {
  const client = useQueryClient();
  const plans = byClient.get(client) ?? new Map<number, UnsavedEdits>();
  byClient.set(client, plans);
  const edits = plans.get(id) ?? createUnsavedEdits();
  plans.set(id, edits);
  return edits;
}

/** Makes a component the owner of the edits typed in it, for as long as it is on screen. */
export function useOwner(edits: UnsavedEdits) {
  const owner = useId();
  useLayoutEffect(() => {
    edits.enter(owner);
    return () => edits.leave(owner);
  }, [edits, owner]);
  return owner;
}

/** Every edit that `plan` does not hold. */
const useMissing = (edits: UnsavedEdits, plan: PlanData) =>
  [...useSyncExternalStore(edits.subscribe, edits.all)].filter(([, edit]) => !edit.isSavedIn(plan));

/** The edits that no field on the Plan tab shows any more. */
export function UnsavedNotes({ edits, plan }: { edits: UnsavedEdits; plan: PlanData }) {
  const notes = useMissing(edits, plan).filter(([, edit]) => edits.isNote(edit));
  if (!notes.length) return null;
  return (
    <section className="pp-plan-refresh" aria-label="Unsaved edits">
      <p>
        These edits were not saved, or the core did not confirm them. Compare them with the Plan
        below and enter again any you still need.
      </p>
      <ul className="pp-unsaved-edits">
        {notes.map(([field, { name }]) => (
          <li key={field}>{name}</li>
        ))}
      </ul>
      <button className="pp-button" type="button" onClick={edits.dismiss}>
        Dismiss unsaved edits
      </button>
    </section>
  );
}

/**
 * What Accept would leave out. The user goes on without exactly the edits named here, so the
 * choice ends when the list changes.
 */
export function useLeftOut(edits: UnsavedEdits, plan: PlanData) {
  const unsaved = useMissing(edits, plan);
  const list = JSON.stringify(unsaved.map(([field, { name }]) => [field, name]));
  const [chosen, setChosen] = useState<string | null>(null);
  const without = chosen === list;
  return {
    waiting: unsaved.length > 0 && !without,
    warning: unsaved.length > 0 && (
      <div role="alert" className="pp-banner" data-kind="stale">
        <p>
          These edits were not saved, or the core did not confirm them. Accept uses only what is
          shown below this list.
        </p>
        <ul className="pp-unsaved-edits">
          {unsaved.map(([field, { name }]) => (
            <li key={field}>{name}</li>
          ))}
        </ul>
        <label className="pp-setting">
          <input
            type="checkbox"
            checked={without}
            onChange={() => setChosen(without ? null : list)}
          />
          Go on without them
        </label>
      </div>
    ),
  };
}
