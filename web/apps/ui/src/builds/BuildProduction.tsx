import { useQuery } from "@tanstack/react-query";
import { useState } from "react";
import { useOutletContext } from "react-router";
import { useModule } from "../core/modules";
import { useSpoolJoin } from "../core/spools";
import { SENDING_POLL_MS, sendQueueQuery } from "../core/sendQueue";
import { useConnection } from "../frame/connection";
import { PointOfUseHelp } from "../frame/PointOfUseHelp";
import { useKeptPage } from "../frame/SignedOutBanner";
import { queryScreenState } from "../screen/queryState";
import { MutationButton, ScreenTemplate } from "../screen/ScreenTemplate";
import { BambuConnectHandoff } from "./BambuConnectHandoff";
import { BuildTabs, type WorkspaceContext } from "./BuildWorkspace";
import { ExportActions } from "./ExportActions";
import { JobPartsPanel } from "./JobPartsPanel";
import { ManagedPlatesHandoff } from "./ManagedPlatesHandoff";
import { SendRowActions } from "./SendRowActions";
import { SendSheet, type SendOutcome } from "./SendSheet";
import {
  buildSends,
  latestAsked,
  buildSendStatus,
  sendPrintersQuery,
  type AskedSend,
  type BuildSend,
  type SendPrinter,
} from "./sends";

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
  onAsk,
}: {
  sends: BuildSend[];
  printers: Map<string, SendPrinter>;
  onAsk: (asked: AskedSend | null) => void;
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
        {sends.map((item, place) => {
          const status = buildSendStatus(item);
          return (
            <tr key={item.id}>
              <td data-label="File">{item.filename}</td>
              <td data-label="Printer">{printers.get(item.printer_id)?.name ?? item.printer_id}</td>
              <td data-label="What happens">
                {item.start ? "Upload and start print" : "Upload only"}
              </td>
              <td data-label="Time">
                <When iso={item.updated_at ?? item.created_at} />
              </td>
              <td data-label="State">
                {status}
                {status === "Failed" && item.error && (
                  <span className="pp-fact-detail">{item.error}</span>
                )}
              </td>
              <td>
                <SendRowActions
                  item={item}
                  onAsk={(isAsked) => onAsk(isAsked ? { item, place } : null)}
                />
              </td>
            </tr>
          );
        })}
      </tbody>
    </table>
  );
}

/**
 * What a Send did, or null once a later change to `item`, its entry in the queue, replaced it. A
 * page that stayed open after the session ended (`signedOut`) reads the list no more.
 */
function outcomeText(
  outcome: SendOutcome,
  item: BuildSend | undefined,
  signedOut: boolean,
): string | null {
  const { file } = outcome;
  const waits = item && buildSendStatus(item) === "Not sent";
  switch (outcome.kind) {
    case "sent":
      return null;
    case "not-sent":
      return item && !waits ? null : `${file} was not sent: ${outcome.reason}`;
    case "lost":
      return signedOut
        ? `Print Partner could not confirm what the core did with ${file}. After you sign in, check the send queue and the printer before you try again.`
        : `Print Partner could not confirm what the core did with ${file}, so the list below shows what the core has. Nothing was sent again.`;
    case "stopping":
      return `Cancelled. ${file} is still being added to the send queue. It will not go to the printer.`;
    case "stopped":
      if (outcome.id === null)
        return `Cancelled before ${file} went to the printer. The core did not confirm whether it is in the send queue${signedOut ? ". After you sign in, look for it there before you send it again" : ", so look for it in the list below"}.`;
      if (item && !waits) return null;
      return `Cancelled before ${file} went to the printer.${waits ? " It is in the list below as Not sent." : ""}`;
  }
}

/** What each Send did, by the number of its sheet. A cancelled one can end after a later one. */
type Outcomes = ReadonlyMap<number, SendOutcome>;

function OutcomeNotices({ outcomes, sends }: { outcomes: Outcomes; sends: BuildSend[] }) {
  const signedOut = useKeptPage() !== null;
  return [...outcomes].map(([sheet, outcome]) => {
    const id = "id" in outcome ? outcome.id : null;
    const text = outcomeText(
      outcome,
      sends.find((item) => item.id === id),
      signedOut,
    );
    if (text === null) return null;
    return (
      <div
        key={sheet}
        role="status"
        className="pp-banner"
        data-kind={outcome.kind === "not-sent" ? "error" : "stale"}
      >
        <p>{text}</p>
      </div>
    );
  });
}

/**
 * The Production tab: this Build's running and failed prints with their Parts and filament
 * warnings, its sends, and "Send a file". Nothing is sent when the tab opens or reloads; only
 * the sheet's Send or the confirmation's Start print sends.
 */
export function BuildProduction() {
  // Another Build is another screen: the workspace takes this one away, with its sheet.
  const { id } = useOutletContext<WorkspaceContext>();
  const connection = useConnection();
  const farm = useModule("farm");
  /** The number of the sheet that is open, or of the last one. */
  const [sheet, setSheet] = useState({ number: 0, open: false });
  const [outcomes, setOutcomes] = useState<Outcomes>(new Map());
  /** The send whose start question opened last, until the user answers it. */
  const [asked, setAsked] = useState<AskedSend | null>(null);
  const queue = useQuery({
    ...sendQueueQuery,
    enabled: farm?.state === "on",
    select: (data) => buildSends(data, id, asked),
    refetchInterval: (query) =>
      query.state.data && buildSends(query.state.data, id).some((item) => item.state === "sending")
        ? SENDING_POLL_MS
        : false,
  });
  // Another window can have moved or sent it before the queue drops it.
  const latest = latestAsked(asked, queue.data ?? []);
  if (latest !== asked) setAsked(latest);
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
        setOutcomes((all) => new Map([...all].filter(([, { kind }]) => kind === "stopping")));
        setSheet(({ number }) => ({ number: number + 1, open: true }));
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
            <OutcomeNotices outcomes={outcomes} sends={sends} />
            {sendButton}
            <SendRows sends={sends} printers={byId} onAsk={setAsked} />
          </>
        )}
        empty={{
          message: "No sends for this Build yet.",
          action: (
            <>
              <OutcomeNotices outcomes={outcomes} sends={[]} />
              {sendButton}
            </>
          ),
        }}
      />
      {sheet.open && farm?.state === "on" && (
        <SendSheet
          key={sheet.number}
          build={id}
          onClose={() => setSheet(({ number }) => ({ number, open: false }))}
          onOutcome={(outcome) =>
            setOutcomes((all) => {
              const next = new Map(all).set(sheet.number, outcome);
              if (outcome.kind === "sent") next.delete(sheet.number);
              return next;
            })
          }
        />
      )}
    </>
  );
}
