import { useIsMutating, type Mutation } from "@tanstack/react-query";

const PLAN_SCOPE = "plan-draft-";
/** The saves of one Build's Plan tab, which run one after another. */
export const planScope = (id: number) => ({ id: `${PLAN_SCOPE}${id}` });

const planSaves = {
  predicate: ({ options }: Mutation) => options.scope?.id.startsWith(PLAN_SCOPE) === true,
};

/**
 * Why `action` is off, or null. An action that publishes, replaces or drops the draft must not
 * pass an edit that the Plan tab is still saving.
 */
export const usePlanSaving = (action: string): string | null =>
  useIsMutating(planSaves) > 0 ? `${action} is off until the Plan has saved your last edit.` : null;
