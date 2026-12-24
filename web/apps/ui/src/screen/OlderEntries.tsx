import type { InfiniteData, UseInfiniteQueryResult } from "@tanstack/react-query";
import { useEffect, useRef, useState, type RefObject } from "react";
import type { ConnectionStatus } from "../frame/connection";
import { queryScreenState } from "./queryState";
import type { ScreenState } from "./ScreenTemplate";

type Paged<P> = UseInfiniteQueryResult<InfiniteData<P>>;

/**
 * queryScreenState for a paged read. A failed older page keeps the loaded pages on screen
 * without the refresh banner, because OlderEntries reports it beside its button.
 */
export function pagedScreenState<P>(
  query: Paged<P>,
  connection: ConnectionStatus,
  isEmpty: (data: InfiniteData<P>) => boolean,
): ScreenState<InfiniteData<P>> {
  if (query.isFetchNextPageError && query.data && connection !== "offline") {
    return { kind: "ready", data: query.data };
  }
  return queryScreenState(query, connection, isEmpty);
}

/** How long older entries wait for a refresh. One that hangs must not keep them away. */
const REFRESH_WAIT_MS = 5_000;

/**
 * Show older entries under a paged table. It loads the next page and moves focus to that
 * page's first row, so focus never falls to the page when the button goes away after the
 * last page. A failed load is reported here, with a Retry that loads the same page again.
 * Loading a page ends a refresh of the loaded ones, and clears the error of one that failed. So
 * it waits for the refresh, and one that hung or failed runs again after the page.
 */
export function OlderEntries<P>({
  query,
  table,
}: {
  query: Paged<P>;
  table: RefObject<HTMLTableElement | null>;
}) {
  const focusRow = useRef<number | null>(null);
  const retry = useRef<HTMLButtonElement>(null);
  const [waiting, setWaiting] = useState<"no" | "yes" | "too-long">("no");
  const refreshAgain = useRef(false);
  const loaded = query.data?.pages.length ?? 0;
  const { fetchNextPage, isFetching, isRefetchError, refetch } = query;
  useEffect(() => {
    if (focusRow.current === null) return;
    const row = table.current?.tBodies[0]?.rows[focusRow.current];
    if (!row) return;
    focusRow.current = null;
    row.focus();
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
    refreshAgain.current ||= isFetching || isRefetchError;
    focusRow.current = table.current?.tBodies[0]?.rows.length ?? null;
    void fetchNextPage();
  };
  const load = () => (isFetching ? setWaiting("yes") : loadNow());
  useEffect(() => {
    if (waiting === "too-long" || (waiting === "yes" && !isFetching)) loadNow();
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
