/**
 * Mutation `meta` for a write whose edit lives only on screen. When it answers 401 the app
 * stays on the page instead of opening sign-in, and the screen shows `SignedOutNote`.
 */
export const KEEP_EDITS = { keepEditsOnSignOut: true };
/** The same for a write that can be sent again as a new one: `edits` gives its values by field. */
export const keepEdits = <Write>(edits: (write: Write) => object) => ({ ...KEEP_EDITS, edits });

/** Whether a mutation opted in with `KEEP_EDITS`. */
export const keepsEdits = (meta: Record<string, unknown> | undefined) =>
  meta?.keepEditsOnSignOut === true;

/** The values by field that a `keepEdits` write carries. */
export const editsOf = (meta: Record<string, unknown> | undefined, write: unknown) =>
  typeof meta?.edits === "function"
    ? Object.entries((meta.edits as (write: unknown) => object)(write))
    : [];
