import { vi } from "vitest";

type Core = (path: string, init?: RequestInit) => Promise<Response>;

const workflow = (label: string) => ({
  build: { id: 2, name: "Bracket kit" },
  sources: { kind: "ready", attached_count: 1 },
  accepted_plan: { kind: "none" },
  working_plan: { kind: "none" },
  stock: { kind: "not_ready" },
  stages: [],
  next_action: {
    kind: "verify_prints",
    label,
    reason: "",
    stage_id: "checkoff",
    target: { plan_id: 2, tab: "checkoff", draft_id: null },
    draft_id: null,
    issue_count: null,
    item_count: null,
    unit_count: null,
  },
  active_work: {
    awaiting_verification: 0,
    failed_jobs: 0,
    failed_verifications: 0,
    printing_jobs: 0,
    queued_jobs: 0,
    remaining_units: 0,
    sending_jobs: 0,
    total_units: 0,
  },
});

export const build = {
  id: 2,
  name: "Bracket kit",
  order_number: null,
  special_request: null,
  part_count: 2,
  accepted_progress: { kind: "empty" },
  build_stale: false,
  freshness: { status: "current", accepted_input_set_id: 1, accepted_at: "2026-10-02T00:05:00Z" },
  archived_at: null,
  last_used_at: null,
  customer: null,
  due_date: null,
};

/**
 * Adds Build 2's Overview to `core`. Its next action reads "Old step" until `write` was called and
 * "New step" from then on. The first read of it is held until `answerOld`, which answers with what
 * the core held when the read began.
 */
export function overviewOf(core: Core) {
  let label = "Old step";
  let answerOld: (() => void) | undefined;
  const fetchMock = vi.fn((path: string, init?: RequestInit) => {
    if (path === "/api/v2/plans/2") return Promise.resolve(Response.json(build));
    if (path === "/api/v2/plans/2/layers")
      return Promise.resolve(Response.json({ profile_id: 2, layers: [] }));
    if (path !== "/api/v2/plans/2/workflow") return core(path, init);
    const answer = Response.json(workflow(label));
    if (answerOld) return Promise.resolve(answer);
    return new Promise<Response>((done) => (answerOld = () => done(answer)));
  });
  return {
    fetchMock,
    asked: () => answerOld !== undefined,
    write: () => void (label = "New step"),
    answerOld: () => answerOld!(),
  };
}
