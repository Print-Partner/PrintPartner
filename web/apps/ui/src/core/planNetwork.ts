/**
 * The Plan tab still waits for the browser's network, as every screen did before GRE-2500: its
 * saves read the draft that the last read left. A write that publishes, replaces or drops that
 * draft waits with it, so it never passes an edit the tab still holds: Restore as draft, Apply on
 * a proposal, and revoking a device. GRE-2544 ends this.
 */
export const PLAN_NETWORK = { networkMode: "online" } as const;
