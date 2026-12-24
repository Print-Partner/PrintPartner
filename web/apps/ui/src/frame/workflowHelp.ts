import { DESTINATIONS, shortcutLabel } from "./destinations";

/** Help's "Plan changes" section, one sentence group per item. */
export const PLAN_HELP: readonly string[] = [
  "Changes to a Plan save to a draft as you make them: a checkbox saves at once, and a typed field, such as a name or a quantity, saves when you leave it or press Enter. A saved draft is kept if the app closes.",
  "The Build does not change until you accept the draft. Review and accept shows what would change first.",
  "Accept first saves a snapshot of the accepted Plan it replaces, when it can; the Accept preview says whether it will. History lists each snapshot, and Restore as draft can bring one back as a new draft.",
];

/**
 * The first-run walk from an empty install to a first Build (GRE-1401). Help and the empty
 * Builds list both show it.
 */
export const FIRST_BUILD_STEPS: readonly string[] = [
  "In Library, press Add Source and name the kit. Upload its ZIP, or add its GitHub repository and let it sync.",
  "In Builds, press Create Build, name the Build and choose that Source as its base.",
  "The new Build opens on its Overview. On its Plan tab, changes save to a draft, and the Build changes only when you accept it.",
];

export type WorkflowTopicId =
  | "sign-in"
  | "today"
  | "draft-accept"
  | "checkoff"
  | "send"
  | "shortcuts";

export interface WorkflowTopic {
  readonly id: WorkflowTopicId;
  readonly title: string;
  readonly triggerLabel: string;
  readonly summary: string;
  readonly steps: readonly string[];
}

export const GLOBAL_SHORTCUTS: readonly { keys: string; action: string }[] = [
  ...DESTINATIONS.map((d) => ({ keys: shortcutLabel(d), action: `Go to ${d.label}` })),
  { keys: "Cmd/Ctrl K", action: "Open or close the command palette" },
  { keys: "F", action: "On Farm and Today, preview Reflow for the queue" },
  { keys: "?", action: "Show keyboard shortcuts and help" },
  { keys: "Esc", action: "Close the open dialog" },
];

export const SHORTCUT_SCOPE_NOTE =
  "G sequences, F and ? work outside text fields when no dialog is open. Cmd/Ctrl K also works in text fields. Escape closes the open dialog.";

export const CHECKOFF_KEY_SUMMARY =
  "On a unit: P marks its Plate, F fills its Part, 0 to 9 set a count, Space ticks it, and Shift with Space or a click picks a run.";

export const CHECKOFF_EMPTY_HINT = `Nothing picked. ${CHECKOFF_KEY_SUMMARY}`;

/**
 * Shared workflow guidance read by HelpDialog and point-of-use triggers.
 * Plan copy comes from `planCopy.ts`, and destination shortcuts come from `destinations.ts`.
 */
export const WORKFLOW_TOPICS = {
  "sign-in": {
    id: "sign-in",
    title: "Sign-in and setup",
    triggerLabel: "Sign-in help",
    summary:
      "Sign in with your owner email and password to open Today, or return to the screen you asked for.",
    steps: [
      "On a new installation, Setup creates the single owner account and opens Today right after registration.",
      "If your session expires and a Plan edit does not save, copy the unsaved text before following the sign-in link beside the save status.",
      "Password reset links go by email only when mail transport is configured; the confirmation screen never prints a reset link.",
    ],
  },
  today: {
    id: "today",
    title: "Today",
    triggerLabel: "Today help",
    summary:
      "Today puts finished printer beds first, then ranked tasks across your open Builds.",
    steps: [
      "Confirm a bed with one press, or pick units across beds and confirm them as one burst with Undo.",
      "When a printer link is down, Today keeps watching prints listed with a link to that Build's Checkoff tab so you can confirm them by hand.",
      "Ranked tasks come from the same workflow projection that Build Overview and MCP read.",
    ],
  },
  "draft-accept": {
    id: "draft-accept",
    title: "Plan changes",
    triggerLabel: "Plan and Accept help",
    summary:
      "Changes save to a draft as you work, and the accepted Build changes only when you accept.",
    steps: PLAN_HELP,
  },
  checkoff: {
    id: "checkoff",
    title: "Checkoff",
    triggerLabel: "Checkoff help",
    summary:
      "Checkoff tracks physical printed and assembled units without changing the accepted Plan.",
    steps: [
      "Switch between Mark printed and Mark assembled, pick units, check the burst preview, and press Record to save one burst.",
      CHECKOFF_KEY_SUMMARY,
      "Each recorded burst shows Undo for that burst, and lost answers retry safely with the same idempotency key.",
    ],
  },
  send: {
    id: "send",
    title: "Production and explicit Send",
    triggerLabel: "Production and Send help",
    summary:
      "Production downloads the STL pack and HTML checklist, and sends sliced files only when you press Send.",
    steps: [
      "Opening Production, choosing a .gcode, .gco, or .bgcode file, reloading, or reconnecting never sends a file to a printer.",
      "Upload only is selected each time Send a file opens. Upload and start print is enabled only when the printer is idle and asks Start this print? first.",
      "If a send stops in Outcome unknown, choose It printed or It did not print to reconcile it. Print Partner never resends an uncertain send on its own.",
    ],
  },
  shortcuts: {
    id: "shortcuts",
    title: "Keyboard shortcuts",
    triggerLabel: "Shortcut help",
    summary:
      "Move between screens, open the command palette, or open Help from the keyboard.",
    steps: [
      SHORTCUT_SCOPE_NOTE,
      "Turn single-key shortcuts (G sequences, F and ?) off or on in Help or the command palette.",
    ],
  },
} as const satisfies Record<WorkflowTopicId, WorkflowTopic>;

/**
 * Topics shown in HelpDialog's Workflow section. Plan changes and Keyboard shortcuts keep
 * their dedicated sections in HelpDialog, so every topic in WORKFLOW_TOPICS appears once.
 */
export const HELP_WORKFLOW_TOPICS: readonly WorkflowTopic[] = [
  WORKFLOW_TOPICS["sign-in"],
  WORKFLOW_TOPICS.today,
  WORKFLOW_TOPICS.checkoff,
  WORKFLOW_TOPICS.send,
];
