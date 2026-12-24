/**
 * Mutation `meta` for a write whose edit lives only on screen. When it answers 401 the app
 * stays on the page instead of opening sign-in, and the screen shows `SignedOutNote`.
 */
export const KEEP_EDITS = { keepEditsOnSignOut: true };
/** The same for a write that can be sent again as a new one: `edits` gives its values by field. */
export const keepEdits = <Write>(edits: (write: Write) => object) => ({ ...KEEP_EDITS, edits });

/**
 * Mutation `meta` for a write that can be sent again with other variables: `same` gives the part
 * that stays the very same object. Without it, the variables are the write.
 */
export const sameWrite = <Write>(same: (write: Write) => object) => ({ same });
/** The object that stands for a write over every time it is sent. */
export const writeOf = (meta: Record<string, unknown> | undefined, variables: object) =>
  typeof meta?.same === "function"
    ? (meta.same as (write: object) => object)(variables)
    : variables;

/** Whether a mutation opted in with `KEEP_EDITS`. */
export const keepsEdits = (meta: Record<string, unknown> | undefined) =>
  meta?.keepEditsOnSignOut === true;

/** The values by field that a `keepEdits` write carries. */
export const editsOf = (meta: Record<string, unknown> | undefined, write: unknown) =>
  typeof meta?.edits === "function"
    ? Object.entries((meta.edits as (write: unknown) => object)(write))
    : [];
