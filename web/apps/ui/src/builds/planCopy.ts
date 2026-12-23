/**
 * How a Plan change saves and lands, in the words Help, the Plan tab and History share
 * (GRE-1140). A draft saves itself as it changes; only Accept changes the Build, and
 * Accept first saves a snapshot of the Plan it replaces when the core can restore one.
 * The old app's guide says changes save with no acceptance step; that is the old
 * behavior and is not copied here.
 */

import { FIRST_BUILD_STEPS, PLAN_HELP } from "../frame/workflowHelp";

export { FIRST_BUILD_STEPS, PLAN_HELP };

/** The Plan tab's line while a draft is open. */
export const DRAFT_OPEN =
  "A draft is open. Changes save to it as you make them, and the Build changes only when you accept. Accept first saves a snapshot of the accepted Plan when it can, and says so before you accept.";

/** The Plan tab's line when no draft is open. */
export const NO_DRAFT =
  "No draft is open, so this shows the accepted Plan. Changing a field below starts a draft that saves as you go; the Build changes only when you accept it.";

/** The Plan tab's line when a save here started a draft and the read after it failed. */
export const DRAFT_UNREAD =
  "Your last save started a draft, but it could not be loaded. The name and order below are what you saved; the rest is the accepted Plan.";

/** History's empty state. */
export const HISTORY_EMPTY =
  "Nothing has happened to this Build yet. Accepted Plans, checkoffs and sends appear here, and so do the snapshots Accept saves of the Plans it replaces. Restore as draft can bring a snapshot back.";

/**
 * The Accept gate's line under the Plates it lists as cleared (GRE-1530). Accept keeps the
 * Plate layout when every unit, its Part's inclusion and its STL stay the same (GRE-1550), so
 * the preview lists Plates only when the Plan's units change.
 */
export const PLATES_CLEARED =
  "The Plan's units change, so Accept clears these Plates. Laying Plates out again is not available in this UI yet.";
