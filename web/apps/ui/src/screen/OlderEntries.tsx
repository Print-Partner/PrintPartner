import {
  useQueryClient,
  type InfiniteData,
  type QueryKey,
  type UseInfiniteQueryResult,
} from "@tanstack/react-query";
import { useEffect, useRef, useState, type RefObject } from "react";
import type { ConnectionStatus } from "../frame/connection";
import { queryScreenState } from "./queryState";
import type { ScreenState } from "./ScreenTemplate";

type Paged<P> = UseInfiniteQueryResult<InfiniteData<P>>;

/**
 * queryScreenState for a paged read. A failed older page keeps the loaded pages on screen
 * without the refresh banner, because OlderEntries reports it beside its button. When the last
 * refresh failed too, the loaded pages are out of date, so the banner stays until a read succeeds.
 */
export function usePagedScreenState<P>(
  query: Paged<P>,
  connection: ConnectionStatus,
  isEmpty: (data: InfiniteData<P>) => boolean,
): ScreenState<InfiniteData<P>> {
  // The query keeps only its last error, which a load of an older page puts in place of this one.
  const [failedRefresh, setFailedRefresh] = useState<Error | null>(null);
  const latest = query.isRefetchError && !query.isFetching ? query.error : failedRefresh;
  const refreshError = query.isError ? latest : null;
  if (refreshError !== failedRefresh) setFailedRefresh(refreshError);
  const state = queryScreenState(query, connection, isEmpty);
  if (state.kind !== "error" || !query.data) return state;
  if (refreshError) return { ...state, message: refreshError.message };
  return query.isFetchNextPageError ? { kind: "ready", data: query.data } : state;
}

/** How long older entries wait for a refresh. One that hangs must not keep them away. */
const REFRESH_WAIT_MS = 5_000;

/**
 * Show older entries under a paged table. It loads the next page and moves focus to that
 * page's first row, so focus never falls to the page when the button goes away after the
 * last page. A failed load is reported here, with a Retry that loads the same page again.
 * Loading a page ends a refresh of the loaded ones, and clears the error of one that failed. So
 * it waits for the refresh, and one that hung or failed runs again after the page. `queryKey` is
 * that of `query`, which can say that nothing is being read for a moment after a refresh began.
 */
export function OlderEntries<P>({
  query,
  queryKey,
  table,
}: {
  query: Paged<P>;
  queryKey: QueryKey;
  table: RefObject<HTMLTableElement | null>;
}) {
  const client = useQueryClient();
  const isReading = () => client.isFetching({ queryKey, exact: true }) > 0;
  /** The pages and rows there were when the user asked for more. */
  const before = useRef<{ pages: number; rows: number } | null>(null);
  const retry = useRef<HTMLButtonElement>(null);
  const [waiting, setWaiting] = useState<"no" | "yes" | "too-long">("no");
  const refreshAgain = useRef(false);
  const loaded = query.data?.pages.length ?? 0;
  const { fetchNextPage, isFetching, isRefetchError, refetch } = query;
  useEffect(() => {
    if (before.current === null || loaded <= before.current.pages) return;
    const rows = table.current?.tBodies[0]?.rows;
    // An older page can be empty, when what it held is gone since.
    (rows?.[before.current.rows] ?? rows?.[rows.length - 1])?.focus();
    before.current = null;
    if (!refreshAgain.current) return;
    refreshAgain.current = false;
    void refetch();
  }, [loaded, table, refetch]);
  // The focused button turns into the alert, so focus moves to its Retry.
  const failed = query.isFetchNextPageError && !query.isFetchingNextPage;
  useEffect(() => {
    if (failed) retry.current?.focus();
  }, [failed]);
  const loadNow = () => {
    setWaiting("no");
    if (!query.hasNextPage) return;
    refreshAgain.current ||= isReading() || isRefetchError;
    before.current = { pages: loaded, rows: table.current?.tBodies[0]?.rows.length ?? 0 };
    void fetchNextPage();
  };
  const load = () => (isReading() ? setWaiting("yes") : loadNow());
  useEffect(() => {
    if (waiting === "too-long" || (waiting === "yes" && !isFetching && !isReading())) loadNow();
  });
  useEffect(() => {
    if (waiting !== "yes") return;
    const timer = setTimeout(() => setWaiting("too-long"), REFRESH_WAIT_MS);
    return () => clearTimeout(timer);
  }, [waiting]);
  if (!query.hasNextPage) return null;
  if (failed) {
    return (
      <div role="alert" className="pp-banner" data-kind="error">
        <p>Could not load older entries.</p>
        <p className="pp-banner-detail">{query.error?.message}</p>
        <button ref={retry} type="button" className="pp-button" onClick={load}>
          Retry
        </button>
      </div>
    );
  }
  const loading = query.isFetchingNextPage || waiting !== "no";
  return (
    <button type="button" className="pp-button" disabled={loading} onClick={load}>
      {loading ? "Loading older entries" : "Show older entries"}
    </button>
  );
}
