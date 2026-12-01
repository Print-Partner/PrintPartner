import { useQueries, useQuery } from "@tanstack/react-query";
import { useId, useState } from "react";
import { Link, useOutletContext } from "react-router";
import { CoreError } from "../core/client";
import { useConnection } from "../frame/connection";
import { fileSize, sourceFilesQuery, type SourceFile } from "../screen/sourceThumb";
import { StepPartTree } from "../screen/StepPartTree";
import { queryScreenState } from "../screen/queryState";
import { NotFound } from "../screen/screens";
import { ScreenTemplate } from "../screen/ScreenTemplate";
import { BuildTabs, buildQuery, type BuildData, type WorkspaceContext } from "./BuildWorkspace";
import { freshnessText, progressText } from "./format";
import { attachedSourcesInLayerOrder, stepFilesOf, type AttachedSource } from "./machine";

function MachineBody({ build, layers }: BuildData) {
  const freshness = freshnessText(build.freshness);
  const sources = attachedSourcesInLayerOrder(layers);
  return (
    <>
      <dl className="pp-facts">
        <div className="pp-fact">
          <dt>Build</dt>
          <dd>{build.name}</dd>
        </div>
        <div className="pp-fact">
          <dt>Progress</dt>
          <dd>
            {progressText(build.accepted_progress)}
            <span className="pp-fact-detail">
              <Link to={`/builds/${build.id}/checkoff`} className="pp-link">
                Open Checkoff
              </Link>
            </span>
          </dd>
        </div>
        <div className="pp-fact">
          <dt>Plan</dt>
          <dd>
            {freshness.headline} (
            <span className="num">{build.part_count}</span>{" "}
            {build.part_count === 1 ? "part" : "parts"})
            <span className="pp-fact-detail">
              <Link to={`/builds/${build.id}/plan`} className="pp-link">
                Open Plan
              </Link>
            </span>
          </dd>
        </div>
      </dl>
      {sources.length === 0 ? (
        <NoAttachedSources buildId={build.id} />
      ) : (
        <StepAssemblies buildId={build.id} sources={sources} />
      )}
    </>
  );
}

function NoAttachedSources({ buildId }: { buildId: number }) {
  const headingId = useId();
  return (
    <section aria-labelledby={headingId}>
      <h2 id={headingId}>STEP assemblies</h2>
      <p>
        This Build has no attached Sources yet. Attach a base Source with a STEP file to inspect its
        assembly here.{" "}
        <Link to={`/builds/${buildId}/sources`} className="pp-link">
          Choose its base Source
        </Link>
      </p>
    </section>
  );
}

function StepAssemblies({
  buildId,
  sources,
}: {
  buildId: number;
  sources: readonly AttachedSource[];
}) {
  const headingId = useId();
  const [defaultOpenKey, setDefaultOpenKey] = useState<string | null>(null);
  const [toggled, setToggled] = useState<Record<string, boolean>>({});
  const queries = useQueries({
    queries: sources.map((source) => sourceFilesQuery(source.id)),
  });

  const entries = sources.map((source, index) => {
    const fileQuery = queries[index]!;
    const stepFiles = fileQuery.data?.revision_id != null ? stepFilesOf(fileQuery.data.files) : [];
    return { source, query: fileQuery, stepFiles };
  });

  const anyPending = entries.some((entry) => entry.query.isPending);
  const anyError = entries.some((entry) => entry.query.isError);
  let firstStepKey: string | null = null;
  let totalStepFiles = 0;
  for (const entry of entries) {
    totalStepFiles += entry.stepFiles.length;
    if (firstStepKey === null && entry.stepFiles.length > 0) {
      firstStepKey = `${entry.source.id}:${entry.stepFiles[0]!.path}`;
    }
  }
  const defaultCandidate = !anyPending && Object.keys(toggled).length === 0 ? firstStepKey : null;
  if (defaultOpenKey === null && defaultCandidate !== null) {
    setDefaultOpenKey(defaultCandidate);
  }
  const activeDefaultKey = defaultOpenKey ?? defaultCandidate;

  return (
    <section aria-labelledby={headingId} aria-busy={anyPending || undefined}>
      <h2 id={headingId}>STEP assemblies</h2>
      {entries.map((entry) =>
        entry.query.isError ? (
          <div key={`err-${entry.source.id}`} role="alert" className="pp-banner" data-kind="error">
            <p>Could not load files for {entry.source.name}.</p>
            <p className="pp-banner-detail">{entry.query.error.message}</p>
            <button type="button" className="pp-button" onClick={() => void entry.query.refetch()}>
              Retry
            </button>
          </div>
        ) : null,
      )}
      {anyPending && totalStepFiles === 0 && <p role="status">Loading STEP files…</p>}
      {!anyPending && !anyError && totalStepFiles === 0 && (
        <div>
          <p>
            None of this Build&apos;s attached Sources contain a STEP (.step or .stp) assembly file.
          </p>
          <p className="pp-machine-actions">
            <Link to={`/builds/${buildId}/sources`} className="pp-link">
              Review Build Sources
            </Link>{" "}
            <Link to="/library" className="pp-link">
              Open Library
            </Link>
          </p>
        </div>
      )}
      {entries.map((entry) =>
        entry.stepFiles.length > 0 ? (
          <SourceStepList
            key={entry.source.id}
            source={entry.source}
            revisionId={entry.query.data?.revision_id ?? null}
            files={entry.stepFiles}
            defaultOpenKey={activeDefaultKey}
            toggled={toggled}
            onToggle={(key, nextOpen) =>
              setToggled((prev) => ({
                ...prev,
                [key]: nextOpen,
              }))
            }
          />
        ) : null,
      )}
    </section>
  );
}

function SourceStepList({
  source,
  revisionId,
  files,
  defaultOpenKey,
  toggled,
  onToggle,
}: {
  source: AttachedSource;
  revisionId: number | null;
  files: readonly SourceFile[];
  defaultOpenKey: string | null;
  toggled: Readonly<Record<string, boolean>>;
  onToggle: (key: string, nextOpen: boolean) => void;
}) {
  const headingId = useId();
  return (
    <section className="pp-machine-source" aria-labelledby={headingId}>
      <h3 id={headingId}>
        <Link to={`/library/${source.id}`} className="pp-link">
          {source.name}
        </Link>{" "}
        <span className="pp-muted">{source.roles.join(", ")}</span>
        {revisionId != null && <span className="pp-muted num"> · rev {revisionId}</span>}
      </h3>
      <ul className="pp-file-list">
        {files.map((file) => {
          const key = `${source.id}:${file.path}`;
          const open = toggled[key] ?? (defaultOpenKey !== null && key === defaultOpenKey);
          return (
            <MachineStepRow
              key={key}
              sourceId={source.id}
              file={file}
              open={open}
              onToggle={() => onToggle(key, !open)}
            />
          );
        })}
      </ul>
    </section>
  );
}

function MachineStepRow({
  sourceId,
  file,
  open,
  onToggle,
}: {
  sourceId: number;
  file: SourceFile;
  open: boolean;
  onToggle: () => void;
}) {
  const panelId = useId();
  const label = open ? "Hide part tree" : "Part tree";
  return (
    <li>
      <div className="pp-file-row">
        <span className="pp-file-name">{file.path}</span>
        <button
          type="button"
          className="pp-button"
          aria-expanded={open}
          aria-controls={open ? panelId : undefined}
          aria-label={`${label} of ${file.path}`}
          onClick={onToggle}
        >
          {label}
        </button>
        <span className="pp-file-size">{fileSize(file.size_bytes)}</span>
      </div>
      {open && (
        <div id={panelId} className="pp-machine-assembly">
          <StepPartTree sourceId={sourceId} path={file.path} searchable />
        </div>
      )}
    </li>
  );
}

/** Read-only Machine tab: shows Rust-converted STEP assemblies from this Build's Sources. */
export function BuildMachine() {
  const { id } = useOutletContext<WorkspaceContext>();
  const connection = useConnection();
  const query = useQuery(buildQuery(id));
  if (query.error instanceof CoreError && query.error.status === 404 && !query.data) {
    return <NotFound />;
  }
  return (
    <ScreenTemplate
      title="Machine"
      subnav={<BuildTabs id={id} />}
      state={queryScreenState(query, connection)}
      renderData={(data) => <MachineBody key={data.build.id} {...data} />}
      empty={{ message: "" }}
    />
  );
}
