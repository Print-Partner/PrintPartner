import {
  hashKey,
  QueryClient,
  QueryClientProvider,
  onlineManager,
  type DefaultError,
  type DefaultedQueryObserverOptions,
  type FetchQueryOptions,
  type QueryKey,
  type QueryObserverOptions,
} from "@tanstack/react-query";
import { useEffect } from "react";
import { createPath, RouterProvider, type createBrowserRouter } from "react-router";
import { isAuthPath, signInFor } from "./auth/next";
import {
  endRequests,
  onUnauthorized,
  RedirectedRead,
  RedirectedWrite,
  requestsEnded,
  signedOut,
} from "./core/client";
import { editsOf, keepsEdits } from "./core/keepEdits";
import { resendable } from "./core/writes";
import { leaveTo } from "./frame/leave";
import { keptPage } from "./frame/SignedOutBanner";
import { forgetTyped, typedHere } from "./frame/typedText";

type AppRouter = ReturnType<typeof createBrowserRouter>;
type MutationOptionsAny = NonNullable<Parameters<QueryClient["defaultMutationOptions"]>[0]>;

/** The lost answer to each write that may have landed, by what is sent again: its variables. */
const lostAnswers = new WeakMap<object, Error>();
/** The lost answer to each edit that may have landed, by Build and field, and the value sent. */
type LostEdits = Map<string, { value: unknown; error: Error }>;

/**
 * A 401 to a write says nothing about an earlier try of it whose answer was lost, so that one's
 * error stands. Once the session has ended the write is not even sent. A Plan field whose save
 * failed can send the same value again as a new write (`keepEdits`), so `lostEdits` finds that one.
 */
function keepLostAnswer<T extends MutationOptionsAny>(options: T, lostEdits: LostEdits) {
  const { mutationFn: send, mutationKey, meta } = options;
  if (!send) return options;
  const edits = (write: object) =>
    editsOf(meta, write).map(([field, value]) => [hashKey([mutationKey, field]), value] as const);
  const lostOf = (write: object) =>
    lostAnswers.get(write) ??
    edits(write)
      .map(([edit, value]) => {
        const lost = lostEdits.get(edit);
        return lost?.value === value ? lost?.error : undefined;
      })
      .find(Boolean);
  const keep = (write: object, error?: Error) => {
    if (error) lostAnswers.set(write, error);
    else lostAnswers.delete(write);
    for (const [edit, value] of edits(write)) {
      if (error) lostEdits.set(edit, { value, error });
      else lostEdits.delete(edit);
    }
  };
  const mutationFn: typeof send = async (variables: unknown, context) => {
    const write = typeof variables === "object" && variables !== null ? variables : context;
    const lost = lostOf(write);
    if (lost && requestsEnded()) throw lost;
    try {
      const answer = await send(variables as never, context);
      keep(write);
      return answer;
    } catch (error) {
      if (lost && signedOut(error)) throw lost;
      keep(write, error instanceof Error && resendable(error) ? error : undefined);
      throw error;
    }
  };
  return { ...options, mutationFn };
}

class AppQueryClient extends QueryClient {
  readonly #lostEdits: LostEdits = new Map();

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
    return {
      ...sent,
      retry: (failures: number, error: Error) =>
        !(error instanceof RedirectedWrite) &&
        !requestsEnded() &&
        (typeof retry === "function" ? retry(failures, error) : retry === true || failures < retry),
    };
  }

  /**
   * The base class does nothing here while the browser is offline, so a retry that a hidden window
   * paused would wait for the network. What the Plan tab holds (`PLAN_NETWORK`) stays held, so
   * nothing may wait for it.
   */
  override resumePausedMutations(): Promise<unknown> {
    if (onlineManager.isOnline()) return super.resumePausedMutations();
    void this.getMutationCache().resumePausedMutations();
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
 * typed while the rest of the address changes.
 */
const pageOf = (pathname: string) => pathname.toLowerCase().split("/", 2).join("/");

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
 * unsaved work (`keepPage`), or while a mutation marked `KEEP_EDITS` (the Plan's header save and
 * autosave) has no answer or just got this one. It is then only to copy from.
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
        const state = { ...(location.state as object | null), note };
        return note && void router.navigate(location, { replace: true, state });
      }
      const kept = keptPage.get();
      if (kept) return note && keptPage.set({ ...kept, note });
      const signIn = signInFor(location);
      if (keepPage || typedHere() || savingEdits(queryClient))
        return keptPage.set({ signIn, note });
      void router.navigate(signIn, { replace: true });
    });
    let page = pageOf(router.state.location.pathname);
    const moved = router.subscribe(({ location }) => {
      const left = pageOf(location.pathname) !== page;
      page = pageOf(location.pathname);
      const kept = keptPage.get();
      const signingIn = isAuthPath(location.pathname);
      if (kept && !left) keptPage.set({ ...kept, signIn: signInFor(location) });
      else if (kept) leaveTo(signingIn ? createPath(location) : signInFor(location));
      else if (requestsEnded() && !signingIn) leaveTo(createPath(location));
      else if (left) forgetTyped();
    });
    return () => {
      refused();
      moved();
      forgetTyped();
      endRequests(false);
      keptPage.set(null);
    };
  }, [router, queryClient]);
}

export function App({ router, queryClient }: { router: AppRouter; queryClient: QueryClient }) {
  useSignInOnUnauthorized(router, queryClient);
  return (
    <QueryClientProvider client={queryClient}>
      <RouterProvider router={router} />
    </QueryClientProvider>
  );
}
