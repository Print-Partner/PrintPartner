import { useQueries, useQuery } from "@tanstack/react-query";
import { useState } from "react";
import { Link } from "react-router";
import { buildsQuery } from "../core/builds";
import { readCore } from "../core/rust";
import { SENDING_POLL_MS, sendQueueQuery, sendStatus, type QueuedSend } from "../core/sendQueue";
import { useConnection } from "../frame/connection";
import { queryScreenState } from "../screen/queryState";
import { ScreenTemplate } from "../screen/ScreenTemplate";
import { QueueFilterRow } from "./QueueFilterRow";
import {
  kitValue,
  matches,
  NO_BUILD,
  NO_KIT,
  orderValue,
  type FilterRow,
  type Filters,
  type FilterValue,
} from "./queueFilters";

/** A Build's layers, read once per Build; shared with the Build thumbnails. */
const layersQuery = (id: number) => ({
  queryKey: ["core", "build", id, "layers"] as const,
  queryFn: ({ signal }: { signal: AbortSignal }) => readCore("listBuildLayers", { id }, signal),
  staleTime: Infinity,
});

type Row = { item: QueuedSend; filter: FilterRow };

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
    select: ({ items }) => items.filter((item) => item.state !== "cancelled"),
    refetchInterval: ({ state }) =>
      state.data?.items.some((item) => item.state === "sending") ? SENDING_POLL_MS : false,
  });
  const builds = useQuery({
    ...buildsQuery,
    enabled: queue.data?.some((item) => item.profile_id !== null) ?? false,
  });
  const buildIds = [...new Set((queue.data ?? []).flatMap((item) => item.profile_id ?? []))];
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
      state={queryScreenState(queue, connection, (items) => items.length === 0)}
      empty={{ message: "No sends in the queue." }}
      renderData={(items) => {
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
              <QueueTable rows={shown} busy={builds.isLoading} />
            )}
          </>
        );
      }}
    />
  );
}

function QueueTable({ rows, busy }: { rows: Row[]; busy: boolean }) {
  return (
    <table className="pp-farm-table" aria-label="Send queue" aria-busy={busy || undefined}>
      <thead>
        <tr>
          <th scope="col">Build</th>
          <th scope="col">File</th>
          <th scope="col">Printer</th>
          <th scope="col">State</th>
        </tr>
      </thead>
      <tbody>
        {rows.map(({ item, filter }) => {
          const build = item.profile_id;
          const name = filter.build.label;
          return (
            <tr key={item.id}>
              <th scope="row">
                {name}
                {build !== null && (
                  <span className="pp-fact-detail">
                    <Link
                      to={`/builds/${build}/production`}
                      className="pp-link"
                      aria-label={`Open Production for ${name}`}
                    >
                      Production
                    </Link>
                  </span>
                )}
              </th>
              <td>{item.filename}</td>
              <td>{filter.printer.label}</td>
              <td>{sendStatus(item)}</td>
            </tr>
          );
        })}
      </tbody>
    </table>
  );
}
