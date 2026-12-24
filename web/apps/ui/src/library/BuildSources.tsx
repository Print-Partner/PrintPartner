import {
  useIsMutating,
  useMutation,
  useMutationState,
  useQuery,
  useQueryClient,
  type QueryClient,
} from "@tanstack/react-query";
import { useEffect, useId, useState, type FormEvent, type ReactNode } from "react";
import { useOutletContext } from "react-router";
import {
  BuildTabs,
  buildQuery,
  type BuildData,
  type WorkspaceContext,
} from "../builds/BuildWorkspace";
import { routePath, routes, type ProfileLayers } from "@print-partner/rust-client";
import { CoreError, fetchCore } from "../core/client";
import { ContractError, RequestContractError } from "../core/rust";
import { sourcesQuery } from "../core/sources";
import { OFFLINE_REASON, useConnection } from "../frame/connection";
import { NextStep } from "../frame/SignedOutBanner";
import { queryScreenState } from "../screen/queryState";
import { NotFound } from "../screen/screens";
import { ScreenTemplate } from "../screen/ScreenTemplate";
import { refusalText, SourceSelect } from "../screen/SourceSelect";
import { LineCell } from "./LibraryScreen";
import { BuildFilesNext } from "./FilesNext";
import { SourceFiles } from "./SourceFiles";
import { acceptedRevisionText, revisionText, type Source } from "./sources";

/** Each Source once, in layer order. A layer with no Source is skipped. */
function sourcesInLayerOrder(
  layers: readonly {
    layer_order: number;
    project_id: number | null;
    project_name: string | null;
  }[],
): { id: number; name: string }[] {
  const seen = new Set<number>();
  const sources: { id: number; name: string }[] = [];
  for (const layer of [...layers].sort((a, b) => a.layer_order - b.layer_order)) {
    if (layer.project_id == null || seen.has(layer.project_id)) continue;
    seen.add(layer.project_id);
    sources.push({ id: layer.project_id, name: layer.project_name ?? "Source" });
  }
  return sources;
}

/** A `setBuildBase` mutation key for one Build. */
const setBaseKey = (buildId: number) => ["core", "setBuildBase", buildId] as const;

function clearSettledBase(client: QueryClient, buildId: number) {
  for (const entry of client.getMutationCache().findAll({ mutationKey: setBaseKey(buildId), exact: true })) {
    if (entry.state.status !== "pending") client.getMutationCache().remove(entry);
  }
}

const READING = "Reading the Build again.";

function errorInfo(error: Error): { conflict: boolean; text: string } {
  const conflict = error instanceof CoreError && error.status === 409;
  const text = conflict
    ? "A base Source is already set on this Build."
    : error instanceof CoreError
      ? refusalText(error.detail ?? error.message)
      : error.message;
  return { conflict, text };
}

/** One PUT (`expected_base_project_id: null`). Redirects are refused by `fetchCore`; 200 with base succeeds. */
async function putBase(buildId: number, projectId: number): Promise<ProfileLayers> {
  const path = routePath("setBuildBase", { id: buildId });
  const request = routes.setBuildBase.request.safeParse({ project_id: projectId, expected_base_project_id: null });
  if (!request.success) throw new RequestContractError(path);
  const response = await fetchCore(path, {
    method: "PUT",
    headers: { accept: "application/json", "content-type": "application/json" },
    body: JSON.stringify(request.data),
  });
  if (response.status !== 200) throw new Error(`the answer was ${response.status}, not 200`);
  const parsed = routes.setBuildBase.response.safeParse(await response.json().catch(() => undefined));
  if (!parsed.success) throw new ContractError(path);
  if (!parsed.data.layers.some((layer) => layer.layer_type === "base")) {
    throw new Error("the answer shows no base layer");
  }
  return parsed.data;
}

/**
 * Sends `setBuildBase` expecting no existing base. The core rejects a conflicting base with 409
 * and writes nothing, so settled errors and in-flight state live in React Query's mutation cache.
 */
function useSetBase(buildId: number) {
  const client = useQueryClient();
  const mutationKey = setBaseKey(buildId);
  const [clearedError, setClearedError] = useState<Error | null>(null);
  const mutation = useMutation({
    mutationKey,
    retry: false,
    mutationFn: (sourceId: number) => putBase(buildId, sourceId),
    // The answer is the Build's layers now: show them at once, closing the form.
    onSuccess: (answer) => {
      client.setQueryData(buildQuery(buildId).queryKey, (old: BuildData | undefined) =>
        old ? { ...old, layers: answer.layers } : old,
      );
    },
    onSettled: () => {
      void client.invalidateQueries({ queryKey: buildQuery(buildId).queryKey, exact: true });
      void client.invalidateQueries({ queryKey: ["core", "workflow", buildId] });
      void client.invalidateQueries({ queryKey: ["core", "tasks"] });
    },
  });
  const sending = useIsMutating({ mutationKey, exact: true }) > 0;
  const errors = useMutationState({
    filters: { mutationKey, exact: true },
    select: (entry) => (entry.state.status === "error" ? (entry.state.error as Error | null) : null),
  });
  const rawError = !sending ? (errors.at(-1) ?? null) : null;
  const lastError = rawError !== null && rawError !== clearedError ? rawError : null;
  const failed = lastError ? errorInfo(lastError) : null;
  const clearRefusal = () => {
    clearSettledBase(client, buildId);
    if (rawError !== null) setClearedError(rawError);
  };
  const send = (sourceId: number) => {
    // Asked at the press so two clicks cannot both send while a request is in flight.
    if (client.isMutating({ mutationKey, exact: true }) > 0) return;
    clearRefusal();
    mutation.mutate(sourceId);
  };
  return { send, sending, failed, clearRefusal };
}

/**
 * A Build with no layers: choose a Library Source as its base. Sends `expected_base_project_id:
 * null` so a delayed duplicate or concurrent write returns 409 instead of replacing a committed
 * base; on 409 this screen reads the Build again to display the existing base.
 */
function SetBaseSource({ buildId }: { buildId: number }) {
  const client = useQueryClient();
  const build = useQuery(buildQuery(buildId));
  // Re-read on mount so cached zero layers never open the form when another client set a base.
  useEffect(() => {
    void client.invalidateQueries(
      { queryKey: buildQuery(buildId).queryKey, exact: true },
      { cancelRefetch: false },
    );
  }, [client, buildId]);
  const { send, sending, failed, clearRefusal } = useSetBase(buildId);
  const readAgain = () => void build.refetch();
  if (sending) return <BaseStatus text="Setting the base Source." />;
  if (failed?.conflict && (!build.isFetchedAfterMount || build.isFetching)) {
    return <BaseStatus text="A base Source is already set on this Build. Reading the Build again." />;
  }
  if (!build.isFetchedAfterMount || build.isFetching) return <BaseStatus text={READING} />;
  if (build.isError) {
    return (
      <BaseStatus
        text={
          <>
            Could not read the Build again.{" "}
            <NextStep
              here="Press Read again to see whether the base Source was set."
              later="look whether the base Source was set."
            />
          </>
        }
        readAgain={readAgain}
        alert={failed?.conflict ? failed.text : undefined}
      />
    );
  }
  if (build.isSuccess && build.data.layers.length === 0) {
    return <BaseForm refusal={failed?.text ?? ""} clearRefusal={clearRefusal} send={send} />;
  }
  return <BaseStatus text={READING} />;
}

/** No form: a send is in flight, or the layers are being read again. */
function BaseStatus({ text, readAgain, alert }: { text: ReactNode; readAgain?: () => void; alert?: string }) {
  return (
    <section aria-label="Base Source">
      <p>This Build has no layers, so it uses no Sources.</p>
      {alert && <p role="alert" className="pp-field-error">{alert}</p>}
      <div className="pp-dialog-actions">
        {readAgain && (
          <button type="button" className="pp-button" onClick={readAgain}>
            Read again
          </button>
        )}
        <span role="status" className="pp-mutation-reason">
          {text}
        </span>
      </div>
    </section>
  );
}

/** Choose a Source and set it as the empty Build's base. */
function BaseForm({
  refusal,
  clearRefusal,
  send,
}: {
  refusal: string;
  clearRefusal: () => void;
  send: (sourceId: number) => void;
}) {
  const offline = useConnection() === "offline";
  const ids = useId();
  const [sourceId, setSourceId] = useState<number | null>(null);
  const why = offline ? OFFLINE_REASON : sourceId === null ? "Choose a Source." : null;
  const submit = (event: FormEvent) => {
    event.preventDefault();
    if (why === null && sourceId !== null) send(sourceId);
  };
  return (
    <form onSubmit={submit} noValidate aria-label="Set base Source">
      <p>This Build has no layers, so it uses no Sources. Choose its base Source to plan it.</p>
      <div className="pp-fields">
        <div className="pp-field">
          <label htmlFor={`${ids}-source`}>Base Source</label>
          <SourceSelect
            id={`${ids}-source`}
            value={sourceId}
            onChange={(next) => {
              clearRefusal();
              setSourceId(next);
            }}
          />
        </div>
      </div>
      {refusal && (
        <p role="alert" className="pp-field-error">
          {refusal}
        </p>
      )}
      <div className="pp-dialog-actions">
        <button
          type="submit"
          className="pp-button pp-button-primary"
          aria-disabled={why === null ? undefined : true}
          aria-describedby={why ? `${ids}-why` : undefined}
        >
          Set base Source
        </button>
        <span id={`${ids}-why`} role="status" className="pp-mutation-reason">
          {why}
        </span>
      </div>
    </form>
  );
}

function SourcesBody({ build, layers }: BuildData) {
  const client = useQueryClient();
  const sources = useQuery(sourcesQuery);
  const based = layers.length > 0;
  useEffect(() => {
    if (based) clearSettledBase(client, build.id);
  }, [client, build.id, based]);
  const byId = new Map(sources.data?.sources.map((source) => [source.id, source]));
  const layered = [...layers].sort((a, b) => a.layer_order - b.layer_order);
  const fileSources = sourcesInLayerOrder(layered);
  if (layered.length === 0) return <SetBaseSource buildId={build.id} />;
  const sourceCells = (source: Source | undefined) => {
    if (!source) {
      const why = sources.isError
        ? `Could not load: ${sources.error.message}`
        : sources.data
          ? "Not in the Library"
          : "Loading";
      return (
        <td colSpan={2}>
          <span className="pp-muted">{why}</span>
        </td>
      );
    }
    return (
      <>
        <td data-label="Current revision">
          <LineCell line={revisionText(source)} />
        </td>
        <td data-label="Accepted Plan uses">
          <LineCell line={acceptedRevisionText(build.freshness, source)} />
        </td>
      </>
    );
  };
  return (
    <>
      {sources.isError && (
        <div role="alert" className="pp-banner" data-kind="error">
          <p>Could not load the Library&apos;s Sources.</p>
          <p className="pp-banner-detail">{sources.error.message}</p>
          <button type="button" className="pp-button" onClick={() => void sources.refetch()}>
            Retry
          </button>
        </div>
      )}
      <table className="pp-sources-table" aria-label="Build Sources">
        <thead>
          <tr>
            <th scope="col">Layer</th>
            <th scope="col">Source</th>
            <th scope="col">Current revision</th>
            <th scope="col">Accepted Plan uses</th>
          </tr>
        </thead>
        <tbody>
          {layered.map((layer) => (
            <tr key={layer.id}>
              <td data-label="Layer">{layer.layer_type}</td>
              <th scope="row">{layer.project_name ?? "No Source"}</th>
              {!layer.project_id ? (
                <td colSpan={2}>
                  <span className="pp-muted">No Source on this layer</span>
                </td>
              ) : (
                sourceCells(byId.get(layer.project_id))
              )}
            </tr>
          ))}
        </tbody>
      </table>
      {fileSources.map((source) => (
        <SourceFiles
          key={source.id}
          sourceId={source.id}
          sourceName={source.name}
          next={<BuildFilesNext sourceId={source.id} kind={byId.get(source.id)?.source_kind} />}
        />
      ))}
    </>
  );
}

/** The Sources tab: each layer's Source and revision, then that Source's files and STL thumbnails. */
export function BuildSources() {
  const { id } = useOutletContext<WorkspaceContext>();
  const connection = useConnection();
  const query = useQuery(buildQuery(id));
  if (query.error instanceof CoreError && query.error.status === 404 && !query.data) {
    return <NotFound />;
  }
  return (
    <ScreenTemplate
      title="Sources"
      subnav={<BuildTabs id={id} />}
      state={queryScreenState(query, connection)}
      renderData={(data) => <SourcesBody {...data} />}
      empty={{ message: "" }}
    />
  );
}
