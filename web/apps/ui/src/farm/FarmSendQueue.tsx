import { useQueries, useQuery } from "@tanstack/react-query";
import { useState } from "react";
import { Link } from "react-router";
import { buildsQuery } from "../core/builds";
import { readCore } from "../core/rust";
import { SENDING_POLL_MS, sendQueueQuery, sendStatus, type QueuedSend } from "../core/sendQueue";
import { useConnection } from "../frame/connection";
import { DetailSheet } from "../frame/DetailSheet";
import { queryScreenState } from "../screen/queryState";
import { QueueUndoBar } from "../screen/queueUndo";
import { ReflowControl } from "../screen/Reflow";
import { ScreenTemplate } from "../screen/ScreenTemplate";
import { QueueFilterRow } from "./QueueFilterRow";
import { QueueGrid, type Row } from "./QueueGrid";
import {
  kitValue,
  matches,
  NO_BUILD,
  NO_KIT,
  orderValue,
  type Filters,
  type FilterValue,
} from "./queueFilters";

/** A Build's layers, read once per Build; shared with the Build thumbnails. */
const layersQuery = (id: number) => ({
  queryKey: ["core", "build", id, "layers"] as const,
  queryFn: ({ signal }: { signal: AbortSignal }) => readCore("listBuildLayers", { id }, signal),
  staleTime: Infinity,
});

export function FarmSendQueue({
  printers,
}: {
  printers: readonly { id: string; name: string }[];
}) {
  const connection = useConnection();
  const [filters, setFilters] = useState<Filters>({});
  // Kits come from each Build's stored layers, read only once someone asks for them.
  const [kitsWanted, setKitsWanted] = useState(false);
  const queue = useQuery({
    ...sendQueueQuery,
    select: ({ items, version }) => ({
      items: items.filter((item) => item.state !== "cancelled"),
      version,
    }),
    refetchInterval: ({ state }) =>
      state.data?.items.some((item) => item.state === "sending") ? SENDING_POLL_MS : false,
  });
  const builds = useQuery({
    ...buildsQuery,
    enabled: queue.data?.items.some((item) => item.profile_id !== null) ?? false,
  });
  const buildIds = [...new Set((queue.data?.items ?? []).flatMap((item) => item.profile_id ?? []))];
  const layers = useQueries({
    queries: buildIds.map((id) => ({ ...layersQuery(id), enabled: kitsWanted })),
  });
  const kits = new Map<number, FilterValue>();
  buildIds.forEach((id, i) => {
    const data = layers[i]?.data;
    // A Build whose layers cannot be read is listed by its Build, not guessed into a kit.
    if (data) kits.set(id, kitValue(data.layers));
    else if (layers[i]?.isError) kits.set(id, { key: `unread:${id}`, label: `Kit unknown (Build #${id})` });
  });
  const kitsLoading = !kitsWanted || buildIds.some((id) => !kits.has(id));
  const buildById = new Map(builds.data?.profiles.map((build) => [build.id, build]));
  const printerNames = new Map(printers.map(({ id, name }) => [id, name]));

  const toRow = (item: QueuedSend): Row => {
    const build = item.profile_id;
    const summary = build === null ? undefined : buildById.get(build);
    return {
      item,
      filter: {
        build:
          build === null
            ? NO_BUILD
            : { key: `build:${build}`, label: summary?.name ?? `Build #${build}` },
        printer: { key: `printer:${item.printer_id}`, label: printerNames.get(item.printer_id) ?? item.printer_id },
        kit: build === null ? NO_KIT : (kits.get(build) ?? { key: "loading", label: "Loading" }),
        order: orderValue(summary?.order_number),
      },
    };
  };

  return (
    <ScreenTemplate
      title="Send queue"
      heading="h2"
      // In every state: a change can be made, and its answer and Undo must show, while the queue
      // loads or once it is empty.
      subnav={
        <>
          <ReflowControl printers={printers} />
          <QueueUndoBar />
        </>
      }
      state={queryScreenState(queue, connection, ({ items }) => items.length === 0)}
      empty={{ message: "No sends in the queue." }}
      renderData={({ items, version }) => {
        const rows = items.map(toRow);
        const shown = rows.filter((row) => matches(row.filter, filters));
        return (
          <>
            <QueueFilterRow
              rows={rows.map((row) => row.filter)}
              shown={shown.length}
              filters={filters}
              onChange={setFilters}
              kitsLoading={kitsLoading}
              onKitsWanted={() => setKitsWanted(true)}
            />
            {shown.length === 0 ? (
              <p>No sends match these filters.</p>
            ) : (
              <QueueGrid
                rows={shown}
                all={items}
                version={version}
                busy={builds.isLoading}
                onReload={() => void queue.refetch()}
                renderDetails={(row, onClose) => <JobDetails row={row} onClose={onClose} />}
              />
            )}
          </>
        );
      }}
    />
  );
}

function When({ iso }: { iso: string | null }) {
  if (!iso) return <>Unknown</>;
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return <>{iso}</>;
  const text = new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "short" });
  return <time dateTime={date.toISOString()}>{text.format(date)}</time>;
}

/** One send's details. Acting on a send stays on the Build's Production tab. */
function JobDetails({ row: { item, filter }, onClose }: { row: Row; onClose: () => void }) {
  const build = item.profile_id;
  return (
    <DetailSheet title={item.filename} onClose={onClose}>
      <dl className="pp-sheet-facts">
        <dt>Build</dt>
        <dd>
          {filter.build.label}
          {build !== null && (
            <span className="pp-fact-detail">
              <Link to={`/builds/${build}/production`} className="pp-link">
                Open Production
              </Link>
            </span>
          )}
        </dd>
        <dt>Printer</dt>
        <dd>{filter.printer.label}</dd>
        <dt>State</dt>
        <dd>
          {sendStatus(item)}
          {item.error && <span className="pp-fact-detail">{item.error}</span>}
        </dd>
        <dt>What happens</dt>
        <dd>{item.start ? "Upload and start print" : "Upload only"}</dd>
        <dt>Checkoff units</dt>
        <dd className="num">{item.unit_count}</dd>
        <dt>Order</dt>
        <dd>{filter.order.label}</dd>
        <dt>Added</dt>
        <dd>
          <When iso={item.created_at} />
        </dd>
        <dt>Updated</dt>
        <dd>
          <When iso={item.updated_at} />
        </dd>
      </dl>
    </DetailSheet>
  );
}
