import {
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
import { keepsEdits, signedOut } from "./auth/SignedOutNote";
import {
  endRequests,
  onUnauthorized,
  RedirectedRead,
  RedirectedWrite,
  requestsEnded,
} from "./core/client";
import { resendable } from "./core/writes";
import { leaveTo } from "./frame/leave";
import { keptPage } from "./frame/SignedOutBanner";
import { forgetTyped, typedHere } from "./frame/typedText";

type AppRouter = ReturnType<typeof createBrowserRouter>;
type MutationOptionsAny = NonNullable<Parameters<QueryClient["defaultMutationOptions"]>[0]>;

/** The lost answer to each write that may have landed, by what is sent again: its variables. */
const lostAnswers = new WeakMap<object, Error>();

/**
 * On a kept page a write is refused before it is sent. That says nothing about an earlier try of
 * the same write whose answer was lost, so that one's error stands.
 */
const keepLostAnswer =
  (send: NonNullable<MutationOptionsAny["mutationFn"]>): typeof send =>
  async (variables: unknown, context) => {
    const write = typeof variables === "object" && variables !== null ? variables : context;
    const lost = lostAnswers.get(write);
    if (lost && requestsEnded()) throw lost;
    lostAnswers.delete(write);
    try {
      return await send(variables as never, context);
    } catch (error) {
      if (error instanceof Error && resendable(error)) lostAnswers.set(write, error);
      throw error;
    }
  };

class AppQueryClient extends QueryClient {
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
    const sent = merged.mutationFn
      ? { ...merged, mutationFn: keepLostAnswer(merged.mutationFn) }
      : merged;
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

/** Keeps the page open for its text, with this sign-in link. It sends nothing more. */
function keep(link: string | null) {
  endRequests(link !== null);
  keptPage.set(link);
}

/** An opted-in write (`KEEP_EDITS`) has no answer yet: its edit may be only on screen. */
const savingEdits = (queryClient: QueryClient) =>
  queryClient
    .getMutationCache()
    .getAll()
    .some(({ options, state }) => keepsEdits(options.meta) && state.status === "pending");

/**
 * A 401 means the owner is signed out: open the sign-in screen, which returns to this page
 * afterwards. Reads report through `fetchCore`; mutations through the mutation cache. The page
 * stays open instead, with `SignedOutBanner`, when the user typed on it, or when a mutation
 * marked `KEEP_EDITS` (the Plan's header save and autosave) is pending or was refused. It is then
 * only to copy from: it sends nothing more, and leaving it loads sign-in afresh, so no save that
 * still waits is sent after all.
 * Sign-in clears the cache. Provisional (GRE-1429 review). The public account screens handle
 * their own answers.
 */
function useSignInOnUnauthorized(router: AppRouter, queryClient: QueryClient) {
  useEffect(() => {
    const signIn = (unsaved = savingEdits(queryClient)) => {
      const location = router.state.location;
      if (isAuthPath(location.pathname) || keptPage.get() !== null) return;
      const link = signInFor(location);
      if (unsaved || typedHere()) return keep(link);
      void router.navigate(link, { replace: true });
    };
    const reads = onUnauthorized(({ write }) => {
      // Some writes are not mutations, such as Spoolman's.
      if (!write || typedHere()) signIn();
    });
    const writes = queryClient.getMutationCache().subscribe((event) => {
      if (event.type !== "updated" || event.action.type !== "error") return;
      if (signedOut(event.action.error)) {
        signIn(keepsEdits(event.mutation.options.meta) || savingEdits(queryClient));
      }
    });
    let page = pageOf(router.state.location.pathname);
    const moved = router.subscribe(({ location }) => {
      const left = pageOf(location.pathname) !== page;
      page = pageOf(location.pathname);
      if (keptPage.get() === null) {
        if (left) forgetTyped();
      } else if (left) {
        leaveTo(isAuthPath(location.pathname) ? createPath(location) : signInFor(location));
      } else keptPage.set(signInFor(location));
    });
    return () => {
      reads();
      writes();
      moved();
      forgetTyped();
      keep(null);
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
