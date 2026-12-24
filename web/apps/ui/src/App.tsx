import {
  QueryClient,
  QueryClientProvider,
  type DefaultError,
  type DefaultedQueryObserverOptions,
  type FetchQueryOptions,
  type QueryKey,
  type QueryObserverOptions,
} from "@tanstack/react-query";
import { useEffect } from "react";
import { RouterProvider, type createBrowserRouter } from "react-router";
import { isAuthPath, signInFor } from "./auth/next";
import { keepsEdits, signedOut } from "./auth/SignedOutNote";
import { onUnauthorized, onWritten, RedirectedRead, RedirectedWrite } from "./core/client";
import { rereadOpen } from "./core/reread";

type AppRouter = ReturnType<typeof createBrowserRouter>;
type MutationOptionsAny = NonNullable<Parameters<QueryClient["defaultMutationOptions"]>[0]>;

class AppQueryClient extends QueryClient {
  #mounts = 0;
  #stopRereads?: () => void;

  override mount(): void {
    super.mount();
    this.#mounts += 1;
    this.#stopRereads ??= onWritten(() => rereadOpen(this));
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
    if (options?._defaulted || !merged.retry) return merged;
    const retry = merged.retry;
    return {
      ...merged,
      retry: (failures: number, error: Error) =>
        !(error instanceof RedirectedWrite) &&
        (typeof retry === "function" ? retry(failures, error) : retry === true || failures < retry),
    };
  }

  /**
   * The base class lets no read go on, once the network or the window is back, until every held
   * write is done. A Plan edit can be held for a refresh of the Plan that is itself waiting to go
   * on, and then neither would. `rereadOpen` sees to a read that a write overtakes.
   *
   * The base class also does nothing here while the browser is offline, so a retry that a hidden
   * window paused would wait for the network. What the Plan tab holds (`PLAN_NETWORK`) stays held.
   */
  override resumePausedMutations(): Promise<unknown> {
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

/** An opted-in write (`KEEP_EDITS`) is in flight or was refused with 401: its edit is unsaved. */
const unsavedWrite = (queryClient: QueryClient) =>
  queryClient
    .getMutationCache()
    .getAll()
    .some(
      ({ options, state }) =>
        keepsEdits(options.meta) &&
        (state.status === "pending" || (state.status === "error" && signedOut(state.error))),
    );

/**
 * A 401 means the owner is signed out: open the sign-in screen, which returns to this page
 * afterwards. Reads report through `fetchCore`; mutations through the mutation cache. A
 * mutation marked `KEEP_EDITS` (the Plan's header save and autosave) never navigates, so
 * its unsaved edit stays on screen with `SignedOutNote`; while one is pending or refused,
 * read 401s (such as the refetch after the failed save) do not navigate either. Every other
 * mutation's 401 opens sign-in as before. Sign-in clears the cache. Provisional (GRE-1429
 * review). The public account screens handle their own answers.
 */
function useSignInOnUnauthorized(router: AppRouter, queryClient: QueryClient) {
  useEffect(() => {
    const signIn = () => {
      const location = router.state.location;
      if (isAuthPath(location.pathname) || unsavedWrite(queryClient)) return;
      void router.navigate(signInFor(location), { replace: true });
    };
    const reads = onUnauthorized(({ write }) => {
      if (!write) signIn();
    });
    const writes = queryClient.getMutationCache().subscribe((event) => {
      if (event.type !== "updated" || event.action.type !== "error") return;
      if (signedOut(event.action.error) && !keepsEdits(event.mutation.options.meta)) signIn();
    });
    return () => {
      reads();
      writes();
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
