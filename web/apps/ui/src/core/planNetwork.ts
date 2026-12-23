import { onlineManager, useIsMutating, type Mutation } from "@tanstack/react-query";
import { useSyncExternalStore } from "react";

/**
 * The Plan tab still waits for the browser's network, as every screen did before GRE-2500: its
 * saves read the draft that the last read left. Restore as draft reads the Plan too. GRE-2544
 * ends this.
 */
export const PLAN_NETWORK = { networkMode: "online" } as const;

const PLAN_SCOPE = "plan-draft-";
/** The saves of one Build's Plan tab, which run one after another. */
export const planScope = (id: number) => ({ id: `${PLAN_SCOPE}${id}` });

const subscribe = (changed: () => void) => onlineManager.subscribe(changed);
const isOnline = () => onlineManager.isOnline();
const planSaves = {
  predicate: ({ options }: Mutation) => options.scope?.id.startsWith(PLAN_SCOPE) === true,
};

/**
 * Why `action` is off, or null. An action that publishes, replaces or drops the draft must not
 * pass an edit the Plan tab still holds, nor wait itself and run later without a new press.
 */
export function usePlanHold(action: string): string | null {
  const online = useSyncExternalStore(subscribe, isOnline);
  const saving = useIsMutating(planSaves) > 0;
  if (!online)
    return `${action} is off: this device has no network, and Plan edits wait until it is back.`;
  return saving ? `${action} is off until the Plan has saved your last edit.` : null;
}
