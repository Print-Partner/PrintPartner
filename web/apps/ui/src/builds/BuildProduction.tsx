import { useQuery } from "@tanstack/react-query";
import { useState } from "react";
import { useOutletContext } from "react-router";
import { useModule } from "../core/modules";
import { useSpoolJoin } from "../core/spools";
import { SENDING_POLL_MS, sendQueueQuery, sendStatus, type QueuedSend } from "../core/sendQueue";
import { useConnection } from "../frame/connection";
import { PointOfUseHelp } from "../frame/PointOfUseHelp";
import { NextStep } from "../frame/SignedOutBanner";
import { queryScreenState } from "../screen/queryState";
import { MutationButton, ScreenTemplate } from "../screen/ScreenTemplate";
import { BambuConnectHandoff } from "./BambuConnectHandoff";
import { BuildTabs, type WorkspaceContext } from "./BuildWorkspace";
import { ExportActions } from "./ExportActions";
import { JobPartsPanel } from "./JobPartsPanel";
import { ManagedPlatesHandoff } from "./ManagedPlatesHandoff";
import { SendRowActions } from "./SendRowActions";
import { SendSheet, type SendOutcome } from "./SendSheet";
import { buildSends, sendPrintersQuery, type SendPrinter } from "./sends";

function When({ iso }: { iso: string | null }) {
  if (!iso) return <>Unknown</>;
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return <>{iso}</>;
  const text = new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "short" });
  return <time dateTime={date.toISOString()}>{text.format(date)}</time>;
}

function SendRows({
  sends,
  printers,
}: {
  sends: QueuedSend[];
  printers: Map<string, SendPrinter>;
}) {
  return (
    <table className="pp-farm-table" aria-label="Sends">
      <thead>
        <tr>
          <th scope="col">File</th>
          <th scope="col">Printer</th>
          <th scope="col">What happens</th>
          <th scope="col">Time</th>
          <th scope="col">State</th>
          <th scope="col">Actions</th>
        </tr>
      </thead>
      <tbody>
        {sends.map((item) => {
          const status = sendStatus(item);
          return (
            <tr key={item.id}>
              <td>{item.filename}</td>
              <td>{printers.get(item.printer_id)?.name ?? item.printer_id}</td>
              <td>{item.start ? "Upload and start print" : "Upload only"}</td>
              <td>
                <When iso={item.updated_at ?? item.created_at} />
              </td>
              <td>
                {status}
                {status === "Failed" && item.error && (
                  <span className="pp-fact-detail">{item.error}</span>
                )}
              </td>
              <td>
                <SendRowActions item={item} />
              </td>
            </tr>
          );
        })}
      </tbody>
    </table>
  );
}

function OutcomeNotice({ outcome }: { outcome: SendOutcome | null }) {
  if (!outcome || outcome.kind === "sent") return null;
  return (
    <div
      role="status"
      className="pp-banner"
      data-kind={outcome.kind === "lost" ? "stale" : "error"}
    >
      {outcome.kind === "lost" ? (
        <p>
          Print Partner could not confirm what the core did.{" "}
          <NextStep
            here="The list below shows what the core has. Nothing was sent again."
            later="check the send queue and the printer before you try again."
          />
        </p>
      ) : (
        <p>Not sent: {outcome.reason}</p>
      )}
    </div>
  );
}

/**
 * The Production tab: this Build's running and failed prints with their Parts and filament
 * warnings, its sends, and "Send a file". Nothing is sent when the tab opens or reloads; only
 * the sheet's Send or the confirmation's Start print sends.
 */
export function BuildProduction() {
  const { id } = useOutletContext<WorkspaceContext>();
  const connection = useConnection();
  const farm = useModule("farm");
  const [sheetOpen, setSheetOpen] = useState(false);
  const [outcome, setOutcome] = useState<SendOutcome | null>(null);
  const queue = useQuery({
    ...sendQueueQuery,
    enabled: farm?.state === "on",
    select: (data) => buildSends(data, id),
    refetchInterval: (query) =>
      query.state.data && buildSends(query.state.data, id).some((item) => item.state === "sending")
        ? SENDING_POLL_MS
        : false,
  });
  const farmOn = farm?.state === "on";
  const printers = useQuery({
    ...sendPrintersQuery,
    enabled: farmOn,
    select: useSpoolJoin(farmOn),
  });
  const byId = new Map((printers.data?.printers ?? []).map((p) => [p.id, p]));

  const sendButton = (
    <MutationButton
      primary
      onClick={() => {
        setOutcome(null);
        setSheetOpen(true);
      }}
    >
      Send a file
    </MutationButton>
  );
  const state =
    farm?.state === "off"
      ? ({
          kind: "module-off",
          module: "Farm",
          wouldShow: "this Build's sends and a sheet to send a sliced file to a printer",
        } as const)
      : farm === undefined
        ? ({ kind: "loading" } as const)
        : queryScreenState(queue, connection, (sends) => sends.length === 0);
  return (
    <>
      <ScreenTemplate
        title="Production"
        subnav={
          <>
            <BuildTabs id={id} />
            <div className="pp-screen-actions">
              <PointOfUseHelp topic="send" />
            </div>
            <ExportActions build={id} />
            <ManagedPlatesHandoff key={`plates-${id}`} build={id} />
            <BambuConnectHandoff key={id} build={id} />
            {farm?.state === "on" && <JobPartsPanel build={id} printers={byId} />}
          </>
        }
        state={state}
        renderData={(sends) => (
          <>
            <OutcomeNotice outcome={outcome} />
            {sendButton}
            <SendRows sends={sends} printers={byId} />
          </>
        )}
        empty={{
          message: "No sends for this Build yet.",
          action: (
            <>
              <OutcomeNotice outcome={outcome} />
              {sendButton}
            </>
          ),
        }}
      />
      {sheetOpen && farm?.state === "on" && (
        <SendSheet
          build={id}
          onClose={(result) => {
            setSheetOpen(false);
            if (result) setOutcome(result);
          }}
        />
      )}
    </>
  );
}
