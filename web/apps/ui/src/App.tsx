import {
  hashKey,
  QueryClient,
  QueryClientProvider,
  type DefaultError,
  type DefaultedQueryObserverOptions,
  type FetchQueryOptions,
  type QueryKey,
  type QueryObserverOptions,
} from "@tanstack/react-query";
import { useEffect, useMemo } from "react";
import { createPath, RouterProvider, type createBrowserRouter } from "react-router";
import { isAuthPath, signInFor } from "./auth/next";
import {
  endRequests,
  notSent,
  onUnauthorized,
  onWritten,
  RedirectedRead,
  RedirectedWrite,
  requestsEnded,
  signedOut,
  signOutInDoubt,
  writesStopped,
} from "./core/client";
import { hasUnsaved, OffScreenEdits, unsavedPlanWork } from "./builds/unsavedEdits";
import { editsOf, keepsEdits, writeOf } from "./core/keepEdits";
import { rereadOpen } from "./core/reread";
import { resendable } from "./core/writes";
import { leaveTo } from "./frame/leave";
import { keptPage, signInNote } from "./frame/SignedOutBanner";
import { forgetTyped, typedHere } from "./frame/typedText";
import { UnsavedWorkProvider } from "./frame/unsavedWork";

type AppRouter = ReturnType<typeof createBrowserRouter>;
type MutationOptionsAny = NonNullable<Parameters<QueryClient["defaultMutationOptions"]>[0]>;

/** The lost answer to each write that may have landed, by what is sent again (`writeOf`). */
const lostAnswers = new WeakMap<object, Error>();
/** The lost answers to edits that may have landed, by Build and field, then by the value sent. */
type LostEdits = Map<string, Map<unknown, Error>>;

/**
 * A 401 to a write says nothing about an earlier try of it whose answer was lost, so that one's
 * error stands. Once the session has ended the write is not even sent. A Plan field whose save
 * failed can send the same value again as a new write (`keepEdits`), so `lostEdits` finds that
 * one. Other values tried in between change nothing about it; only a save that worked does.
 */
function keepLostAnswer<T extends MutationOptionsAny>(options: T, lostEdits: LostEdits) {
  const { mutationFn: send, mutationKey, meta } = options;
  if (!send) return options;
  const edits = (write: object) =>
    editsOf(meta, write).map(([field, value]) => [hashKey([mutationKey, field]), value] as const);
  const lostOf = (write: object) =>
    lostAnswers.get(writeOf(meta, write)) ??
    edits(write)
      .map(([edit, value]) => lostEdits.get(edit)?.get(value))
      .find(Boolean);
  const keep = (write: object, error: Error) => {
    lostAnswers.set(writeOf(meta, write), error);
    for (const [edit, value] of edits(write))
      lostEdits.set(edit, new Map(lostEdits.get(edit)).set(value, error));
  };
  const mutationFn: typeof send = async (variables: unknown, context) => {
    const write = typeof variables === "object" && variables !== null ? variables : context;
    const lost = lostOf(write);
    if (lost && requestsEnded()) throw lost;
    try {
      const answer = await send(variables as never, context);
      lostAnswers.delete(writeOf(meta, write));
      for (const [edit] of edits(write)) lostEdits.delete(edit);
      return answer;
    } catch (error) {
      if (lost && (signedOut(error) || notSent(error))) throw lost;
      if (error instanceof Error && resendable(error)) keep(write, error);
      else lostAnswers.delete(writeOf(meta, write));
      throw error;
    }
  };
  return { ...options, mutationFn };
}

/** How long after its first try a write may be sent again. Later, the user has moved on. */
const RETRY_WITHIN_MS = 30_000;

/**
 * Retries a write by itself. TanStack Query holds a retry while the window is hidden, so a change
 * could go out long after it was pressed, once the user is back. This one goes when it is due, or
 * the write fails, as it does when the computer slept during a try or between two.
 */
function retryOnTime<T extends MutationOptionsAny>(
  options: T,
  mayRetry: (failures: number, error: Error) => boolean,
) {
  const { mutationFn: send, retryDelay = (failures: number) => 1000 * 2 ** failures } = options;
  if (!send) return options;
  const mutationFn: typeof send = async (variables, context) => {
    const began = Date.now();
    for (let failures = 0; ; failures += 1) {
      try {
        return await send(variables, context);
      } catch (thrown) {
        const error = thrown as Error;
        if (!mayRetry(failures, error)) throw error;
        const delay = typeof retryDelay === "function" ? retryDelay(failures, error) : retryDelay;
        await new Promise((done) => setTimeout(done, delay));
        if (Date.now() > began + RETRY_WITHIN_MS) throw error;
      }
    }
  };
  return { ...options, mutationFn, retry: false };
}

class AppQueryClient extends QueryClient {
  readonly #lostEdits: LostEdits = new Map();
  #mounts = 0;
  #stopRereads?: () => void;

  override mount(): void {
    super.mount();
    this.#mounts += 1;
    this.#stopRereads ??= onWritten(() => requestsEnded() || rereadOpen(this));
  }

  override unmount(): void {
    super.unmount();
    this.#mounts -= 1;
    if (this.#mounts > 0) return;
    this.#stopRereads?.();
    this.#stopRereads = undefined;
  }

  override defaultQueryOptions<
    TQueryFnData = unknown,
    TError = DefaultError,
    TData = TQueryFnData,
    TQueryData = TQueryFnData,
    TQueryKey extends QueryKey = QueryKey,
    TPageParam = never,
  >(
    options:
      | QueryObserverOptions<TQueryFnData, TError, TData, TQueryData, TQueryKey, TPageParam>
      | DefaultedQueryObserverOptions<TQueryFnData, TError, TData, TQueryData, TQueryKey>,
  ): DefaultedQueryObserverOptions<TQueryFnData, TError, TData, TQueryData, TQueryKey> {
    const merged = super.defaultQueryOptions(options);
    if (options._defaulted || merged.retry === false) return merged;
    const retry = merged.retry ?? 3;
    return {
      ...merged,
      retry: (failures: number, error: TError) =>
        !(error instanceof RedirectedRead) &&
        (typeof retry === "function" ? retry(failures, error) : retry === true || failures < retry),
    };
  }

  override fetchQuery<
    TQueryFnData,
    TError = DefaultError,
    TData = TQueryFnData,
    TQueryKey extends QueryKey = QueryKey,
    TPageParam = never,
  >(
    options: FetchQueryOptions<TQueryFnData, TError, TData, TQueryKey, TPageParam>,
  ): Promise<TData> {
    if (options.retry !== undefined) return super.fetchQuery(options);
    const defaultRetry = this.getDefaultOptions().queries?.retry;
    const retry =
      typeof defaultRetry === "boolean" || typeof defaultRetry === "number" ? defaultRetry : false;
    return super.fetchQuery({ ...options, retry });
  }

  override defaultMutationOptions<T extends MutationOptionsAny>(options?: T): T {
    const merged = super.defaultMutationOptions(options);
    if (options?._defaulted) return merged;
    const sent = keepLostAnswer(merged, this.#lostEdits);
    const retry = merged.retry;
    if (!retry) return sent;
    return retryOnTime(
      sent,
      (failures, error) =>
        !(error instanceof RedirectedWrite) &&
        !writesStopped() &&
        (typeof retry === "function" ? retry(failures, error) : retry === true || failures < retry),
    );
  }

  /**
   * The base class lets no read go on, once the network or the window is back, until every paused
   * write is done. `rereadOpen` sees to a read that a write overtakes. Only a write that waits for
   * its turn is paused here, and the one before it starts it.
   */
  override resumePausedMutations(): Promise<unknown> {
    return Promise.resolve();
  }
}

/**
 * The core is the only judge of "online" (`frame/connection.tsx`), so requests never wait for the
 * browser's network. By default TanStack Query holds them while the browser is offline: a core on
 * this computer would then never be read, and a held change would go out on reconnect, long after
 * it was pressed.
 */
export function createQueryClient(): QueryClient {
  return new AppQueryClient({
    defaultOptions: {
      // "always" would also turn off the refetch on reconnect.
      queries: { refetchOnWindowFocus: false, networkMode: "always", refetchOnReconnect: true },
      mutations: { networkMode: "always" },
    },
  });
}

/**
 * A section of the app is one page: a Build's Plan and the Library's dialogs keep what the user
 * typed while the rest of the address changes. The name is the route's, as an address can spell it
 * in other ways.
 */
const pageOf = ({ matches }: AppRouter["state"]) =>
  matches.flatMap(({ route }) => route.path?.split("/") ?? []).find((word) => word !== "");

/** An opted-in write (`KEEP_EDITS`) has no answer yet: its edit may be only on screen. */
const savingEdits = (queryClient: QueryClient) =>
  queryClient
    .getMutationCache()
    .getAll()
    .some(({ options, state }) => keepsEdits(options.meta) && state.status === "pending");

/**
 * A 401 means the owner is signed out: open the sign-in screen, which returns to this page
 * afterwards. `fetchCore` reports every one, so no caller can miss this. The page stays open
 * instead, with `SignedOutBanner`, when the user typed on it, when the request says that it holds
 * unsaved work (`keepPage`), while a mutation marked `KEEP_EDITS` (the Plan's header save and
 * autosave) has no answer or just got this one, or while a Plan has an edit that is not saved, also
 * on another page. It is then only to copy from.
 *
 * Either way, and after **Sign out**, this load of the app sends nothing more (`endRequests`), and
 * going from the sign-in screens, or from a kept page, to anything else loads the app afresh. So no
 * save, retry or timer from the old session is left to reach the next one. Provisional (GRE-1429
 * review). The public account screens handle their own
 * refusals.
 */
function useSignInOnUnauthorized(router: AppRouter, queryClient: QueryClient) {
  useEffect(() => {
    const refused = onUnauthorized(({ keepPage, note, account, isPublic }) => {
      const location = router.state.location;
      const signingIn = isAuthPath(location.pathname);
      // The answer to an old code can come when a password has opened another page.
      if (account || (signingIn && isPublic)) return;
      // A write from before can still wait for its retry behind the sign-in screens.
      endRequests(true);
      if (signingIn) {
        return note && signInNote.set(note);
      }
      const kept = keptPage.get();
      if (kept) return note && keptPage.set({ ...kept, note });
      const signIn = signInFor(location);
      if (keepPage || typedHere() || savingEdits(queryClient) || hasUnsaved(queryClient)) {
        const unsaved = <OffScreenEdits client={queryClient} />;
        return keptPage.set({ signIn, note, unsaved });
      }
      void router.navigate(signIn, { replace: true });
    });
    let page = pageOf(router.state);
    const moved = router.subscribe((state) => {
      const { location } = state;
      const left = pageOf(state) !== page;
      page = pageOf(state);
      const kept = keptPage.get();
      const signingIn = isAuthPath(location.pathname);
      if (kept && !left) keptPage.set({ ...kept, signIn: signInFor(location) });
      else if (kept) leaveTo(signingIn ? createPath(location) : signInFor(location));
      else if ((requestsEnded() || (left && signOutInDoubt())) && !signingIn) leaveTo(createPath(location));
      else if (left) forgetTyped();
    });
    return () => {
      refused();
      moved();
      forgetTyped();
      endRequests(false);
      keptPage.set(null);
      signInNote.set(null);
    };
  }, [router, queryClient]);
}

export function App({ router, queryClient }: { router: AppRouter; queryClient: QueryClient }) {
  useSignInOnUnauthorized(router, queryClient);
  const unsavedWork = useMemo(() => unsavedPlanWork(queryClient), [queryClient]);
  return (
    <QueryClientProvider client={queryClient}>
      <UnsavedWorkProvider value={unsavedWork}>
        <RouterProvider router={router} />
      </UnsavedWorkProvider>
    </QueryClientProvider>
  );
}
