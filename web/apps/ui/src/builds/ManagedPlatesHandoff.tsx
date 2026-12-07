import {
  useMutation,
  useQuery,
  useQueryClient,
  type QueryClient,
  type UseQueryResult,
} from "@tanstack/react-query";
import { useEffect, useId, useState } from "react";
import { CoreError } from "../core/client";
import { reason } from "../core/writes";
import { OFFLINE_REASON, useConnection } from "../frame/connection";
import { downloadCoreFile } from "./exportDownload";
import {
  deliverPlateToSlicer,
  managedArchivePath,
  managedPlatesQuery,
  resolvePickerSelection,
  slicerPickerQuery,
  type DefaultPickerStatus,
  type ManagedPlate,
  type PickerSelection,
  type ReadyPlateWorkspace,
  type SlicerDelivery,
  type SlicerPicker,
} from "./managedPlates";
import { PlatePreview } from "./PlatePreview";

const SLICER_REFRESH_CODES = new Set([
  "slicer_default_unavailable",
  "slicer_instance_not_found",
  "slicer_instance_unavailable",
]);

const PLATE_REFRESH_CODES = new Set([
  "plate_revision_changed",
  "plates_not_published",
  "stale_accepted_plan",
  "unplaced_units",
]);

function countLabel(count: number, singular: string, plural: string): string {
  return `${count} ${count === 1 ? singular : plural}`;
}

function defaultStatusMessage(status: DefaultPickerStatus): string {
  switch (status.kind) {
    case "active":
      return `Configured default: ${status.instance.name}.`;
    case "missing":
      return "No default slicer is configured. Print Partner did not choose one automatically; pick a slicer below, or use Download managed 3MF.";
    case "unavailable":
      return "No available default slicer is active. Print Partner did not switch slicers automatically; pick an available slicer below, or use Download managed 3MF.";
    case "selection-unavailable":
      return "Your previously selected slicer is no longer available. Choose an available local slicer, or use Download managed 3MF.";
    default: {
      const _exhaustive: never = status;
      return _exhaustive;
    }
  }
}

function isDesktopOnlyError(error: unknown): error is CoreError {
  return error instanceof CoreError && (error.status === 404 || error.status === 403);
}

function visibleErrorDetail(error: unknown): string | null {
  if (!error) return null;
  if (error instanceof CoreError && error.status === 401) return null;
  return error instanceof Error ? reason(error) : String(error);
}

function refreshOnStaleError(queryClient: QueryClient, build: number, error: unknown): void {
  if (!(error instanceof CoreError) || !error.code) return;
  if (SLICER_REFRESH_CODES.has(error.code)) {
    void queryClient.invalidateQueries({ queryKey: slicerPickerQuery().queryKey });
  }
  if (PLATE_REFRESH_CODES.has(error.code)) {
    void queryClient.invalidateQueries({ queryKey: managedPlatesQuery(build).queryKey });
  }
}

function ActionButton({
  label,
  busy,
  blockedReason,
  onPress,
}: {
  label: string;
  busy: boolean;
  blockedReason: string | null;
  onPress: () => void;
}) {
  const reasonId = useId();
  const disabled = busy || blockedReason !== null;
  return (
    <div className="pp-mutation">
      <button
        type="button"
        className="pp-button"
        aria-disabled={disabled || undefined}
        aria-describedby={blockedReason ? reasonId : undefined}
        onClick={() => {
          if (!disabled) onPress();
        }}
      >
        {label}
      </button>
      {blockedReason && (
        <span id={reasonId} className="pp-mutation-reason">
          {blockedReason}
        </span>
      )}
    </div>
  );
}

function SlicerPickerArea({
  selectId,
  pickerQuery,
  selection,
  busy,
  onSelect,
}: {
  selectId: string;
  pickerQuery: UseQueryResult<SlicerPicker>;
  selection: PickerSelection | null;
  busy: boolean;
  onSelect: (id: string) => void;
}) {
  if (pickerQuery.isPending) {
    return <p className="pp-muted">Loading local slicers…</p>;
  }
  if (pickerQuery.isError) {
    if (isDesktopOnlyError(pickerQuery.error)) {
      const detail =
        pickerQuery.error.status === 403 && pickerQuery.error.detail
          ? ` (${pickerQuery.error.detail})`
          : "";
      return (
        <p className="pp-muted">
          Local slicer handoff is only available in the local desktop app{detail}. Download managed
          3MF still works.
        </p>
      );
    }
    return (
      <div role="alert" className="pp-banner" data-kind="error">
        <p>Could not load local slicers: {reason(pickerQuery.error)}</p>
        <button type="button" className="pp-button" onClick={() => void pickerQuery.refetch()}>
          Retry
        </button>
      </div>
    );
  }
  if (!selection || selection.kind === "empty") {
    return (
      <p className="pp-muted">No local slicers are configured. Download managed 3MF still works.</p>
    );
  }
  if (selection.kind === "none-available") {
    return (
      <div className="pp-field">
        <label htmlFor={selectId}>Local slicer</label>
        <select id={selectId} value="" disabled>
          <option value="">No available local slicer</option>
          {selection.instances.map((instance) => (
            <option key={instance.id} value={instance.id} disabled>
              {instance.name} (unavailable)
            </option>
          ))}
        </select>
        <p className="pp-muted">
          All configured local slicer inboxes are unavailable. Download managed 3MF instead.
        </p>
      </div>
    );
  }
  return (
    <div className="pp-field">
      <label htmlFor={selectId}>Local slicer</label>
      <select
        id={selectId}
        value={selection.selected?.id ?? ""}
        disabled={busy}
        onChange={(event) => onSelect(event.currentTarget.value)}
      >
        <option value="">Choose a local slicer</option>
        {selection.instances.map((instance) => (
          <option key={instance.id} value={instance.id} disabled={!instance.available}>
            {instance.name}
            {instance.available ? "" : " (unavailable)"}
          </option>
        ))}
      </select>
      <p className="pp-muted">{defaultStatusMessage(selection.defaultStatus)}</p>
    </div>
  );
}

function handoffDisabledReason({
  offline,
  unplacedCount,
  pickerPending,
  selection,
}: {
  offline: boolean;
  unplacedCount: number;
  pickerPending: boolean;
  selection: PickerSelection | null;
}): string | null {
  if (offline) return OFFLINE_REASON;
  if (unplacedCount > 0) return "Place every unit on a Plate before handing off to a slicer.";
  if (pickerPending || !selection) return "Waiting for local slicer status.";
  if (selection.kind === "none-available") return "No local slicer inbox is available.";
  if (selection.kind === "ready" && !selection.selected) {
    return "Choose an available local slicer first.";
  }
  return null;
}

function PlateRow({
  plate,
  showHandoff,
  handoffReason,
  sendingThis,
  anyBusy,
  onHandoff,
}: {
  plate: ManagedPlate;
  showHandoff: boolean;
  handoffReason: string | null;
  sendingThis: boolean;
  anyBusy: boolean;
  onHandoff: (ordinal: number) => void;
}) {
  return (
    <li className="pp-managed-plate-row">
      <div className="pp-managed-plate-header">
        <div className="pp-managed-plate-info">
          <strong>
            Plate <span className="num">{plate.ordinal}</span>
          </strong>{" "}
          <span>{plate.printer.name}</span>{" "}
          <span className="pp-muted">
            ({plate.printer.model},{" "}
            <span className="num">{countLabel(plate.units.length, "unit", "units")}</span>)
          </span>
        </div>
        {showHandoff && (
          <ActionButton
            label={
              sendingThis
                ? `Sending Plate ${plate.ordinal}…`
                : `Send Plate ${plate.ordinal} to slicer`
            }
            busy={anyBusy}
            blockedReason={handoffReason}
            onPress={() => onHandoff(plate.ordinal)}
          />
        )}
      </div>
      <PlatePreview plate={plate} />
    </li>
  );
}

function DeliveryNotice({
  ordinal,
  delivery,
  instanceName,
}: {
  ordinal: number;
  delivery: SlicerDelivery;
  instanceName: string;
}) {
  return (
    <div role="status" className="pp-banner">
      <p>
        {delivery.already_delivered
          ? `Plate ${ordinal} was already handed off to ${instanceName} as `
          : `Handed off Plate ${ordinal} to ${instanceName} as `}
        <code className="pp-digest">{delivery.filename}</code>. Open or copy it in your slicer; no
        print was sent.
      </p>
    </div>
  );
}

function readyDownloadReason(offline: boolean, unplacedCount: number): string | null {
  if (offline) return OFFLINE_REASON;
  if (unplacedCount > 0) return "Place every unit on a Plate before downloading.";
  return null;
}

function selectedPickerInstance(selection: PickerSelection | null) {
  return selection?.kind === "ready" ? selection.selected : null;
}

function resolveDeliveredPlate(
  delivery: SlicerDelivery | undefined,
  ordinal: number | undefined,
  instances: readonly { id: string; name: string }[] | undefined,
) {
  if (!delivery || ordinal === undefined) return null;
  const instanceName =
    instances?.find((item) => item.id === delivery.instance_id)?.name ?? delivery.instance_id;
  return { ordinal, delivery, instanceName };
}

function ManagedPlatesReady({
  build,
  workspace,
}: {
  build: number;
  workspace: ReadyPlateWorkspace;
}) {
  const queryClient = useQueryClient();
  const offline = useConnection() === "offline";
  const selectId = useId();
  const [chosenInstanceId, setChosenInstanceId] = useState<string | undefined>(undefined);
  const pickerQuery = useQuery({
    ...slicerPickerQuery(),
    enabled: workspace.plates.length > 0,
  });

  useEffect(() => {
    if (
      chosenInstanceId !== undefined ||
      !pickerQuery.isSuccess ||
      !pickerQuery.isFetchedAfterMount ||
      pickerQuery.isFetching
    ) {
      return;
    }
    const initial = resolvePickerSelection(pickerQuery.data, undefined);
    if (initial.kind === "ready" && initial.selected) {
      setChosenInstanceId(initial.selected.id);
    }
  }, [
    chosenInstanceId,
    pickerQuery.data,
    pickerQuery.isFetchedAfterMount,
    pickerQuery.isFetching,
    pickerQuery.isSuccess,
  ]);

  const download = useMutation({
    mutationFn: () => downloadCoreFile(managedArchivePath(build, workspace.plate_revision_id)),
    networkMode: "always",
    retry: false,
    onError: (error) => refreshOnStaleError(queryClient, build, error),
  });

  const handoff = useMutation({
    mutationFn: ({ ordinal, instanceId }: { ordinal: number; instanceId: string }) =>
      deliverPlateToSlicer(build, {
        plate_revision_id: workspace.plate_revision_id,
        plate_ordinal: ordinal,
        instance_id: instanceId,
      }),
    networkMode: "always",
    retry: false,
    onError: (error) => refreshOnStaleError(queryClient, build, error),
  });

  if (workspace.plates.length === 0) {
    return <p className="pp-muted">This Plate revision has no Plates.</p>;
  }

  const selection = pickerQuery.data
    ? resolvePickerSelection(pickerQuery.data, chosenInstanceId)
    : null;
  const unplacedCount = workspace.unplaced.length;
  const downloadReason = readyDownloadReason(offline, unplacedCount);
  const anyBusy = download.isPending || handoff.isPending;
  const showHandoff =
    pickerQuery.isPending || selection?.kind === "ready" || selection?.kind === "none-available";
  const handoffReason = handoffDisabledReason({
    offline,
    unplacedCount,
    pickerPending: pickerQuery.isPending,
    selection,
  });

  const downloadError = visibleErrorDetail(download.error);
  const handoffError = visibleErrorDetail(handoff.error);
  const delivered = resolveDeliveredPlate(
    handoff.data,
    handoff.variables?.ordinal,
    pickerQuery.data?.instances,
  );
  const activeInstance = selectedPickerInstance(selection);

  const triggerHandoff = (ordinal: number) => {
    if (anyBusy || handoffReason !== null || !activeInstance) return;
    if (chosenInstanceId === undefined) {
      setChosenInstanceId(activeInstance.id);
    }
    handoff.reset();
    handoff.mutate({ ordinal, instanceId: activeInstance.id });
  };

  return (
    <>
      <p className="pp-muted pp-managed-plates-revision">
        Plate revision <span className="num">{workspace.plate_revision_number}</span>
      </p>

      {unplacedCount > 0 && (
        <div role="status" className="pp-banner" data-kind="attention">
          <p>
            <span className="num">{countLabel(unplacedCount, "unit is", "units are")}</span>{" "}
            unplaced. Place every unit on a Plate before exporting or handing off to a slicer.
          </p>
        </div>
      )}

      <div className="pp-export-action">
        <ActionButton
          label={download.isPending ? "Preparing download" : "Download managed 3MF"}
          busy={anyBusy}
          blockedReason={downloadReason}
          onPress={() => download.mutate()}
        />
        {downloadError && (
          <div role="alert" className="pp-banner" data-kind="error">
            <p>{downloadError}</p>
          </div>
        )}
      </div>

      <SlicerPickerArea
        selectId={selectId}
        pickerQuery={pickerQuery}
        selection={selection}
        busy={anyBusy}
        onSelect={(nextId) => {
          setChosenInstanceId(nextId);
          handoff.reset();
        }}
      />

      {handoffError && (
        <div role="alert" className="pp-banner" data-kind="error">
          <p>{handoffError}</p>
        </div>
      )}

      {delivered && (
        <DeliveryNotice
          ordinal={delivered.ordinal}
          delivery={delivered.delivery}
          instanceName={delivered.instanceName}
        />
      )}

      <ul className="pp-managed-plates-list" aria-label="Accepted managed Plates">
        {workspace.plates.map((plate) => (
          <PlateRow
            key={plate.plate_id}
            plate={plate}
            showHandoff={showHandoff}
            handoffReason={handoffReason}
            sendingThis={handoff.isPending && handoff.variables.ordinal === plate.ordinal}
            anyBusy={anyBusy}
            onHandoff={triggerHandoff}
          />
        ))}
      </ul>
    </>
  );
}

/**
 * Managed Plates download and explicit local slicer handoff for an accepted Plan on the
 * Production tab. Never hands off automatically or launches external processes.
 */
export function ManagedPlatesHandoff({ build }: { build: number }) {
  const headingId = useId();
  const platesQuery = useQuery(managedPlatesQuery(build));

  let body;
  if (platesQuery.isPending) {
    body = <p className="pp-muted">Loading managed Plates…</p>;
  } else if (platesQuery.isError) {
    body = (
      <div role="alert" className="pp-banner" data-kind="error">
        <p>Could not load managed Plates.</p>
        <p className="pp-banner-detail">{reason(platesQuery.error)}</p>
        <button type="button" className="pp-button" onClick={() => void platesQuery.refetch()}>
          Retry
        </button>
      </div>
    );
  } else if (platesQuery.data.kind === "empty_plan") {
    body = <p className="pp-muted">Accept a Plan with included Parts to prepare managed Plates.</p>;
  } else if (platesQuery.data.kind === "setup") {
    body = <p className="pp-muted">No managed Plates have been saved for the accepted Plan yet.</p>;
  } else {
    body = <ManagedPlatesReady build={build} workspace={platesQuery.data} />;
  }

  return (
    <section
      aria-labelledby={headingId}
      aria-busy={platesQuery.isPending || undefined}
      className="pp-managed-plates"
    >
      <h2 id={headingId}>Managed Plates</h2>
      {body}
    </section>
  );
}
