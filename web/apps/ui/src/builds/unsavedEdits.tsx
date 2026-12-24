import { useQueryClient, type QueryClient } from "@tanstack/react-query";
import { useId, useLayoutEffect, useState, useSyncExternalStore } from "react";

/** The last value typed in one field, as the user would be told of it. */
interface Edit {
  name: string;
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
  names: Readonly<Record<string, string>>;
}

/**
 * The edits of one Build's Plan that the core has not saved, one for each field. It outlives the
 * Plan tab, so an edit stays named when its field goes and when its save fails after that.
 */
function createUnsavedEdits() {
  let edits: ReadonlyMap<string, Edit> = new Map();
  let clock = 0;
  const onScreen = new Set<string>();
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
    type: (owner: string, field: string, name: string) =>
      change((next) => next.set(field, { name, at: ++clock, state: "typed", owner })),
    /** The field holds its saved value again, or the one a save on its way carries. */
    clear: (field: string) => edits.has(field) && change((next) => next.delete(field)),
    send: (owner: string, names: SentEdits["names"]): SentEdits => {
      const at = ++clock;
      change((next) =>
        Object.entries(names).forEach(([field, name]) =>
          next.set(field, { name, at, state: "sent", owner }),
        ),
      );
      return { at, owner, names };
    },
    saved: ({ at, names }: SentEdits) =>
      change((next) =>
        Object.keys(names).forEach((field) => !isNewer(field, at) && next.delete(field)),
      ),
    failed: ({ at, owner, names }: SentEdits) =>
      change((next) =>
        Object.entries(names).forEach(
          ([field, name]) =>
            !isNewer(field, at) && next.set(field, { name, at, state: "failed", owner }),
        ),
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

/** The edits that no field on the Plan tab shows any more. */
export function UnsavedNotes({ edits }: { edits: UnsavedEdits }) {
  const notes = [...useSyncExternalStore(edits.subscribe, edits.all)].filter(([, edit]) =>
    edits.isNote(edit),
  );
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
export function useLeftOut(edits: UnsavedEdits) {
  const unsaved = [...useSyncExternalStore(edits.subscribe, edits.all)];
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
