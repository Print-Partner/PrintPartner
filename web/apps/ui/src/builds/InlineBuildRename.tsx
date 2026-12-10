import type { ProfileSummary } from "@print-partner/rust-client";
import { useQueryClient } from "@tanstack/react-query";
import { Pencil } from "lucide-react";
import { useEffect, useId, useRef, useState, type ReactNode } from "react";
import { OFFLINE_REASON, useConnection } from "../frame/connection";
import "./inline-rename.css";
import { cachedBuilds, renameBuild, renameFailureText, renameRefusal } from "./renameBuild";

type Mode =
  | { kind: "view" }
  /** `failure` is the core's refusal of the last save, cleared when the name changes. */
  | { kind: "editing"; draft: string; failure: string | null; saving: boolean };

/**
 * What the last save or undo did, shown after the editor closes. While `undoing`, Undo is in
 * flight; `failure` is why the last Undo failed, shown beside Undo so it can be tried again.
 */
type Note =
  | { kind: "renamed"; from: string; to: string; undoing: boolean; failure: string | null }
  | { kind: "restored"; name: string };

const VIEW: Mode = { kind: "view" };

/** "old → new", read aloud as "old to new". */
function Change({ from, to }: { from: string; to: string }) {
  return (
    <>
      <span className="pp-rename-name">{from}</span> <span aria-hidden="true">→</span>
      <span className="pp-rename-sr"> to</span> <span className="pp-rename-name">{to}</span>
    </>
  );
}

/**
 * Renames a Build in place, in one edit (GRE-2214): the pencil button opens the name for editing, Enter or
 * leaving the field saves it, and Escape puts the old name back without saving. While the name
 * is edited it shows `old → new`, or why the core would refuse it: a blank name or another
 * Build's name. After a save, Undo puts the old name back with one more write. Offline, the
 * pencil button and Undo stay focusable but say why they do nothing, and nothing is sent.
 * `children` is what shows the name when it is not being edited.
 */
export function InlineBuildRename({
  build,
  children,
}: {
  build: ProfileSummary;
  children?: ReactNode;
}) {
  const client = useQueryClient();
  const offline = useConnection() === "offline";
  /** The connection now, for a save or undo that checks it after an await or a stale render. */
  const offlineNow = useRef(offline);
  offlineNow.current = offline;
  const [mode, setMode] = useState<Mode>(VIEW);
  const [note, setNote] = useState<Note | null>(null);
  const busy = useRef(false);
  /** False once Escape or a save closes the editor, so the input's last blur saves nothing. */
  const editing = useRef(false);
  const focus = useRef<"input" | "button" | null>(null);
  const input = useRef<HTMLInputElement>(null);
  const button = useRef<HTMLButtonElement>(null);
  const inputId = useId();
  const reasonId = useId();
  const offlineId = useId();

  useEffect(() => {
    if (focus.current === "input" && input.current) {
      input.current.focus();
      input.current.select();
    } else if (focus.current === "button") {
      button.current?.focus();
    }
    focus.current = null;
  }, [mode.kind]);

  const edit = () => {
    if (offlineNow.current) return;
    editing.current = true;
    focus.current = "input";
    setNote(null);
    setMode({ kind: "editing", draft: build.name, failure: null, saving: false });
  };

  /** `refocus` returns focus to the pencil button; a blur that saved leaves it where the user moved it. */
  const close = (refocus: boolean) => {
    editing.current = false;
    focus.current = refocus ? "button" : null;
    setMode(VIEW);
  };

  /**
   * `refocus` is true for Enter: a failure puts focus back in the field. A save started by
   * leaving the field never pulls focus back, so the user can always tab or click away.
   */
  async function save(draft: string, refocus: boolean) {
    if (busy.current || !editing.current || offlineNow.current) return;
    const name = draft.trim();
    if (name === build.name) return close(refocus);
    if (renameRefusal(draft, build.id, cachedBuilds(client)) !== null) return;
    busy.current = true;
    const from = build.name;
    setMode({ kind: "editing", draft, failure: null, saving: true });
    try {
      await renameBuild(client, build.id, name);
      setNote({ kind: "renamed", from, to: name, undoing: false, failure: null });
      close(refocus);
    } catch (error: unknown) {
      setMode({ kind: "editing", draft, failure: renameFailureText(error, name), saving: false });
      if (refocus) input.current?.focus();
    } finally {
      busy.current = false;
    }
  }

  async function undo(renamed: Extract<Note, { kind: "renamed" }>) {
    if (busy.current || offlineNow.current) return;
    busy.current = true;
    setNote({ ...renamed, undoing: true, failure: null });
    try {
      await renameBuild(client, build.id, renamed.from);
      // Undo is about to go away with the note, so focus goes back to the pencil button.
      button.current?.focus();
      setNote({ kind: "restored", name: renamed.from });
    } catch (error: unknown) {
      const failure = `Undo failed. ${renameFailureText(error, renamed.from)}`;
      setNote({ ...renamed, undoing: false, failure });
    } finally {
      busy.current = false;
    }
  }

  const undoOff = note?.kind === "renamed" && (note.undoing || offline);
  const status = note && (
    <p role="status" className="pp-rename-note" aria-busy={undoOff && !offline}>
      {note.kind === "renamed" ? (
        <>
          Renamed <Change from={note.from} to={note.to} />.{" "}
          <button
            type="button"
            className="pp-button"
            aria-disabled={undoOff || undefined}
            aria-describedby={offline ? offlineId : undefined}
            onClick={() => {
              if (!undoOff) void undo(note);
            }}
          >
            Undo rename
          </button>
          {note.undoing && " Putting the old name back."}
          {note.failure !== null && <span className="pp-field-error">{note.failure}</span>}
        </>
      ) : (
        <>Name restored to {note.name}.</>
      )}
    </p>
  );
  const offlineReason = offline && (
    <span id={offlineId} className="pp-rename-reason">
      {OFFLINE_REASON}
    </span>
  );

  if (mode.kind === "view") {
    return (
      <span className="pp-rename">
        {children}
        <button
          ref={button}
          type="button"
          className="pp-button pp-rename-open"
          aria-label={`Rename ${build.name}`}
          aria-disabled={offline || undefined}
          aria-describedby={offline ? offlineId : undefined}
          title="Rename"
          onClick={edit}
        >
          <Pencil aria-hidden="true" size={16} />
        </button>
        {offlineReason}
        {status}
      </span>
    );
  }

  const { draft, failure, saving } = mode;
  const name = draft.trim();
  const reason = failure ?? renameRefusal(draft, build.id, cachedBuilds(client));
  return (
    <form
      className="pp-rename pp-field"
      aria-busy={saving}
      onSubmit={(event) => {
        event.preventDefault();
        void save(draft, true);
      }}
    >
      <label htmlFor={inputId}>Build name</label>
      <input
        ref={input}
        id={inputId}
        value={draft}
        readOnly={saving}
        autoComplete="off"
        spellCheck={false}
        aria-invalid={reason !== null}
        aria-describedby={reasonId}
        onChange={(event) =>
          setMode({ kind: "editing", draft: event.target.value, failure: null, saving })
        }
        onKeyDown={(event) => {
          if (event.key !== "Escape" || saving) return;
          event.preventDefault();
          event.stopPropagation();
          close(true);
        }}
        onBlur={() => {
          // After the core refused this name, leaving the field must not send it again.
          if (!saving && failure === null) void save(draft, false);
        }}
      />
      <span id={reasonId} aria-live="polite" className="pp-rename-reason">
        {saving ? (
          "Saving the new name."
        ) : offline ? (
          <span className="pp-field-error">{OFFLINE_REASON}</span>
        ) : reason !== null ? (
          <span className="pp-field-error">{reason}</span>
        ) : name !== build.name ? (
          <span className="pp-rename-preview">
            <Change from={build.name} to={name} />. Enter saves, Escape cancels.
          </span>
        ) : (
          "Enter saves, Escape cancels."
        )}
      </span>
    </form>
  );
}
