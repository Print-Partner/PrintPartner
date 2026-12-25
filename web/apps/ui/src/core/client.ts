/**
 * The one way UI code reaches the Rust core. Requests stay on the page's own
 * origin: the Rust core serves this UI in the desktop app and Docker, and the
 * Vite dev server forwards core paths to PP_UI_CORE_URL.
 *
 * Typed reads go through `readCore` in ./rust.ts, which builds on this function
 * with the generated client's routes and schemas.
 */
import { problemSchema } from "@print-partner/rust-client";

/** One field the core refused: a JSON Pointer into the request body, and the core's reason. */
export type FieldProblem = { pointer: string; detail: string };

/**
 * One Source file a download refused (`source_files_unavailable`): the Source, the file's
 * path in it, and the core's reason code, such as `missing` or `digest_mismatch`.
 */
export type UnavailableSourceFile = { source: string; relative_path: string; reason: string };

export class CoreError extends Error {
  /** The problem's `errors` list: each refused field, in the core's order. */
  errors: readonly FieldProblem[] = [];
  /** The problem's `files` list: each Source file a download refused, in the core's order. */
  files: readonly UnavailableSourceFile[] = [];
  /**
   * True when the body is the core's own problem: `application/problem+json`, valid against the
   * generated `Problem` schema, with a `status` equal to this answer's. A proxy page, a cut-off
   * body or a malformed member such as `"code": null` leaves it false.
   */
  problem = false;
  /** False when this page refused the request itself (`refuseEnded`), so the core never saw it. */
  sent = true;
  /** The problem's `type`, when the body is the core's own problem. */
  type?: string;
  /** The Required unit a Plate refusal names, and the printer it was meant for. */
  unit?: { token: string; printerId?: string };

  constructor(
    readonly status: number,
    path: string,
    readonly detail?: string,
    /** The problem's Node-compatible `code`, such as `draft_changed`. */
    readonly code?: string,
    readonly conflictingBuilds: readonly HoldingBuild[] = [],
  ) {
    super(`Rust core answered ${status} for ${path}${detail ? `: ${detail}` : ""}`);
    this.name = "CoreError";
  }
}

const redirectDetail = (method: string, path: string, status: number, followed: boolean) =>
  followed
    ? `${method} ${path} followed a redirect; its answer was not trusted`
    : `${method} ${path} was answered with a redirect${status ? ` (${status})` : ""}; it was not followed`;

export class RedirectedWrite extends Error {
  constructor(method: string, path: string, status: number, followed = false) {
    super(`${redirectDetail(method, path, status, followed)}, so whether it applied is unknown`);
    this.name = "RedirectedWrite";
  }
}

export class RedirectedRead extends Error {
  constructor(method: string, path: string, status: number, followed = false) {
    super(redirectDetail(method, path, status, followed));
    this.name = "RedirectedRead";
  }
}

/**
 * Browsers answer a manual redirect as `opaqueredirect` with status 0, and Node's fetch returns
 * the 3xx itself. `redirected` catches a runtime that followed it anyway.
 */
const redirectAnswer = (response: Response) =>
  response.type === "opaqueredirect" ||
  response.redirected ||
  (response.status >= 300 && response.status < 400);

/** A Build a refusal names, such as the one holding an order. `profileId` is null when absent. */
export interface HoldingBuild {
  name: string;
  profileId: number | null;
}

/** The problem code, detail, holding Builds and refused fields, when present. */
async function problem(response: Response): Promise<{
  own?: boolean;
  type?: string;
  detail?: string;
  code?: string;
  conflictingBuilds?: HoldingBuild[];
  errors?: FieldProblem[];
  files?: UnavailableSourceFile[];
  unit?: CoreError["unit"];
}> {
  const body: unknown = await response.json().catch(() => undefined);
  if (typeof body !== "object" || body === null) return {};
  const media = response.headers.get("content-type")?.split(";")[0]?.trim().toLowerCase();
  const own =
    media === "application/problem+json" &&
    problemSchema.safeParse(body).success &&
    (body as Record<string, unknown>).status === response.status;
  const text = (key: string) => {
    const value: unknown = (body as Record<string, unknown>)[key];
    return typeof value === "string" ? value : undefined;
  };
  const builds: unknown = (body as Record<string, unknown>).builds;
  const conflictingBuilds = Array.isArray(builds)
    ? builds.flatMap((build: unknown): HoldingBuild[] => {
        if (typeof build !== "object" || build === null) return [];
        const { name, profile_id } = build as Record<string, unknown>;
        if (typeof name !== "string" || !name.trim()) return [];
        const profileId = Number.isSafeInteger(profile_id) && (profile_id as number) > 0;
        return [{ name, profileId: profileId ? (profile_id as number) : null }];
      })
    : [];
  const listed: unknown = (body as Record<string, unknown>).errors;
  const errors = Array.isArray(listed)
    ? listed.flatMap((entry: unknown) => {
        const { pointer, detail } = (
          typeof entry === "object" && entry !== null ? entry : {}
        ) as Record<string, unknown>;
        return typeof pointer === "string" && typeof detail === "string"
          ? [{ pointer, detail }]
          : [];
      })
    : [];
  const refused: unknown = (body as Record<string, unknown>).files;
  const files = Array.isArray(refused)
    ? refused.flatMap((entry: unknown) => {
        const { source, relative_path, reason } = (
          typeof entry === "object" && entry !== null ? entry : {}
        ) as Record<string, unknown>;
        return typeof source === "string" &&
          typeof relative_path === "string" &&
          typeof reason === "string"
          ? [{ source, relative_path, reason }]
          : [];
      })
    : [];
  const [type, detail, code] = [own ? text("type") : undefined, text("detail"), text("code")];
  const token = text("token");
  const unit = token === undefined ? undefined : { token, printerId: text("printer_id") };
  return { own, type, detail, code, conflictingBuilds, errors, files, unit };
}

// One leading slash only: "//host" and "/\host" are cross-origin in browsers. Tabs and
// newlines are refused too, because URL parsing strips them and can turn "/\n/host"
// into "//host".
const SAME_ORIGIN_PATH = /^\/(?![/\\])(?![\s\S]*[\t\r\n])/;

/** True for a path on this page's own origin, such as `/builds/3`. */
export const isSameOriginPath = (path: string) => SAME_ORIGIN_PATH.test(path);

/**
 * `keepPage` when the page holds unsaved work that the app cannot see for itself. `note` is what
 * the kept page says first, when no other place on it does.
 */
export type Unauthorized = { keepPage?: boolean; note?: string };
/**
 * `account` when only a password or a code was refused, which ends no session. `isPublic` when the
 * request needs no session (`PUBLIC`), as those do.
 */
type UnauthorizedAnswer = Unauthorized & { account: boolean; isPublic: boolean };

/**
 * A request the core refused because the session has ended. For a write that was `sent` this says
 * nothing of what became of it: a browser sends a request again when a kept connection drops, and
 * this can be the answer to the second try of a write that landed.
 */
export const signedOut = (error: unknown): error is CoreError =>
  error instanceof CoreError && error.status === 401;
/** A request this page refused itself (`refuseEnded`). */
export const notSent = (error: unknown): error is CoreError =>
  error instanceof CoreError && !error.sent;
/** A sent request that got such a refusal, so a write may have landed. */
export const sentSignedOut = (error: unknown) => signedOut(error) && error.sent;

const unauthorized = new Set<(answer: UnauthorizedAnswer) => void>();

/**
 * Calls `listener` whenever the core answers 401, to any read or write and before its caller
 * hears of it, so the app can open sign-in. Returns the function that stops the calls.
 */
export function onUnauthorized(listener: (answer: UnauthorizedAnswer) => void): () => void {
  unauthorized.add(listener);
  return () => void unauthorized.delete(listener);
}

let ended = false;

/**
 * Whether the session this page was loaded for has ended. The next one can be on other data, such
 * as a restored backup, and what this page holds or waits to send must not reach that. So nothing
 * is sent until the app is loaded afresh, except what the sign-in screens need.
 */
export const endRequests = (now: boolean) => {
  ended = now;
  inDoubt = false;
};
export const requestsEnded = () => ended;

/** Set while the core may have ended the session, but its answer to that was lost. */
let inDoubt = false;
/** Settles once every sign-out that is on its way has its answer, or has lost it. */
let signingOut: Promise<unknown> | undefined;
/** Set only while `endSession` starts its own request, which waits for no other one. */
let endingSignal: AbortSignal | undefined;
/** True when this page sends no more writes: its session ended, or may have. */
export const writesStopped = () => ended || inDoubt;
export const signOutInDoubt = () => inDoubt;

/** While waiting for sign-out, a new edit would be lost without confirmation. */
const signOutListeners = new Set<() => void>();
export const isSigningOut = () => signingOut !== undefined;
export function onSignOutChange(listener: () => void) {
  signOutListeners.add(listener);
  return () => void signOutListeners.delete(listener);
}

/** What the page says after such a sign-out, as long as it stays open. */
export const SENDS_NOTHING =
  "This page now saves and sends nothing. To keep working here, reload it.";

/** How long an answer to a sign-out may take before it counts as lost. */
export const SIGN_OUT_ANSWER_MS = 15_000;

function signOutRequest<T>(send: () => Promise<T>): Promise<T> {
  const request = new AbortController();
  endingSignal = request.signal;
  let answer: Promise<T>;
  try {
    answer = send();
  } finally {
    endingSignal = undefined;
  }
  let timer: ReturnType<typeof setTimeout>;
  const late = new Promise<never>((_, reject) => {
    timer = setTimeout(() => {
      reject(new Error("The core did not answer in time"));
      // A late logout response can clear the cookie from a later sign-in.
      request.abort();
    }, SIGN_OUT_ANSWER_MS);
  });
  return Promise.race([answer, late]).finally(() => clearTimeout(timer));
}

/**
 * Signs out or revokes this device. Writes wait for the answer for up to `SIGN_OUT_ANSWER_MS`.
 * If the answer is lost, the user may have signed in from another tab since the session ended.
 * This page then sends no write until it is loaded afresh. Reads still go
 * out: the first 401 to one tells that the session did end. The sign-out can be sent again, but a
 * refusal of that one says nothing about the first, so the doubt stays.
 */
export async function endSession<T>(send: () => Promise<T>): Promise<T> {
  const answer = signOutRequest(send);
  const settled = answer.then(
    () => endRequests(true),
    (error: unknown) => {
      if (!ended && !(error instanceof CoreError && error.status < 500)) inDoubt = true;
    },
  );
  const all = Promise.all([signingOut, settled]);
  signingOut = all;
  for (const listener of signOutListeners) listener();
  void all.then(() => {
    if (signingOut !== all) return;
    signingOut = undefined;
    for (const listener of signOutListeners) listener();
  });
  await settled;
  return answer;
}

/** What takes a password or a code. */
const ACCOUNT: ReadonlySet<string> = new Set([
  "/auth/login",
  "/auth/register",
  "/auth/pairing-codes/redeem",
  "/auth/forgot-password",
  "/auth/reset-password",
]);
/** What the sign-in screens use, and whether the core answers at all: none of it takes a session. */
const PUBLIC: ReadonlySet<string> = new Set([...ACCOUNT, "/health", "/auth/status"]);

/**
 * Refuses a request once the page's session ended: a definite refusal, unlike a lost answer. It
 * speaks of this try only, since one before it can have landed.
 */
export function refuseEnded(path: string, write = false) {
  if (!(ended || (write && inDoubt)) || PUBLIC.has(path)) return;
  const error = ended
    ? new CoreError(401, path, "You were signed out, so this try was not sent.")
    : new CoreError(
        0,
        path,
        "Sign-out did not finish, so this try was not sent. Reload the page to go on.",
      );
  error.problem = true;
  error.sent = false;
  throw error;
}

type FetchOptions = Unauthorized & { rejectRedirect?: boolean; asks?: boolean };

/**
 * Ends this page's session. Every 401 comes here, and no caller can hide one. So does a restore
 * that is done or may be, which ends every session.
 */
export function reportUnauthorized({ keepPage, note }: Unauthorized = {}, path = "") {
  const answer = { keepPage, note, account: ACCOUNT.has(path), isPublic: PUBLIC.has(path) };
  for (const listener of unauthorized) listener(answer);
}

const written = new Set<() => void>();

/**
 * Calls `listener` when a write has its answer, or has lost it. What a read answered before that
 * can be out of date. Returns the function that stops the calls.
 */
export function onWritten(listener: () => void): () => void {
  written.add(listener);
  return () => void written.delete(listener);
}

async function send(path: string, init: RequestInit, changesData: boolean, options?: FetchOptions) {
  try {
    if (changesData && endingSignal) {
      init.signal = init.signal ? AbortSignal.any([endingSignal, init.signal]) : endingSignal;
    }
    const response = await fetch(path, init);
    // Before the listeners hear of the write: a page whose session ended reads nothing again. What
    // a redirect led to is not the core's refusal, where none is followed.
    const isAnswer = init.redirect !== "manual" || !redirectAnswer(response);
    if (response.status === 401 && isAnswer) reportUnauthorized(options, path);
    return response;
  } finally {
    if (changesData) for (const listener of written) listener();
  }
}

/** `asks` marks a request that changes nothing, though its method is a write's. */
export async function fetchCore(
  path: string,
  init?: RequestInit,
  options?: FetchOptions,
): Promise<Response> {
  if (!SAME_ORIGIN_PATH.test(path)) {
    throw new TypeError(
      `Core requests take a same-origin path such as /health, got ${JSON.stringify(path)}`,
    );
  }
  const method = (init?.method ?? "GET").toUpperCase();
  const write = method !== "GET" && method !== "HEAD";
  const manual = write || options?.rejectRedirect === true;
  const changesData = write && !options?.asks;
  // The sign-out request must reach fetch before endSession clears its signal.
  const isHeld = changesData && !endingSignal;
  while (isHeld && signingOut) await signingOut;
  refuseEnded(path, isHeld);
  // A followed 307 or 308 sends the write again to the Location.
  const sent: RequestInit = { ...init, credentials: "same-origin" };
  if (manual) sent.redirect = "manual";
  const response = await send(path, sent, changesData, options);
  if (manual && redirectAnswer(response)) {
    throw write
      ? new RedirectedWrite(method, path, response.status, response.redirected)
      : new RedirectedRead(method, path, response.status, response.redirected);
  }
  if (!response.ok) {
    const { own, type, detail, code, conflictingBuilds, errors, files, unit } =
      await problem(response);
    const error = new CoreError(response.status, path, detail, code, conflictingBuilds);
    error.errors = errors ?? [];
    error.files = files ?? [];
    error.problem = own ?? false;
    error.type = type;
    error.unit = unit;
    throw error;
  }
  return response;
}

/**
 * Resolves when the Rust core answers GET /health with JSON. A static server or
 * SPA fallback answers that path with index.html, which must not count.
 */
export async function checkCoreHealth(signal?: AbortSignal): Promise<void> {
  const init = { headers: { accept: "application/json" }, signal };
  const response = await fetchCore("/health", init);
  if (!response.headers.get("content-type")?.includes("application/json")) {
    throw new CoreError(response.status, "/health");
  }
}
