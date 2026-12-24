import type {
  FarmPrinterList,
  FirstRunStatus,
  ProfileList,
  RouteResponse,
  SourceList,
} from "@print-partner/rust-client";
import { useMutation, useQuery, type UseQueryResult } from "@tanstack/react-query";
import { useId, useState, type FormEvent, type ReactNode } from "react";
import { Link, useSearchParams } from "react-router";
import { buildsQuery } from "../core/builds";
import { writeCore } from "../core/rust";
import { sourcesQuery } from "../core/sources";
import { reason } from "../core/writes";
import { OFFLINE_REASON, useConnection } from "../frame/connection";
import { NextStep, useKeptPage } from "../frame/SignedOutBanner";
import { FIRST_BUILD_STEPS } from "../frame/workflowHelp";
import { queryScreenState } from "../screen/queryState";
import { ScreenTemplate } from "../screen/ScreenTemplate";
import {
  deriveFirstRunState,
  FIRST_RUN_STEPS,
  firstRunPrintersQuery,
  firstRunQuery,
  formatImportBytes,
  parseFirstRunStep,
  type DerivedFirstRunState,
  type FirstRunStepId,
} from "./firstRun";

type ProbeKind = "moonraker" | "prusalink";
type ProbeResult = RouteResponse<"probePrinter">;

const KIND_LABELS: Record<string, string> = {
  moonraker: "Moonraker",
  prusalink: "PrusaLink",
};

function Fact({ term, children }: { term: string; children: ReactNode }) {
  return (
    <div className="pp-fact">
      <dt>{term}</dt>
      <dd>{children}</dd>
    </div>
  );
}

function DataStep({ status }: { status: FirstRunStatus }) {
  const headingId = useId();
  const summary = status.data_state === "imported" ? status.import_summary : null;
  if (!summary) {
    return (
      <section aria-labelledby={headingId} className="pp-first-run-panel">
        <h2 id={headingId}>Your data</h2>
        <p>
          This installation started with a fresh Rust data folder. Your Builds, Sources, and
          settings start empty.
        </p>
        <p>
          To bring over a stopped Node installation or backup archive into a new empty folder, run:
        </p>
        <pre className="pp-first-run-code">
          <code>pp-server import --from &lt;source&gt; --data &lt;new empty folder&gt;</code>
        </pre>
        <p className="pp-muted">
          Importing only reads your original Node data folder and never modifies it.
        </p>
      </section>
    );
  }
  return (
    <section aria-labelledby={headingId} className="pp-first-run-panel">
      <h2 id={headingId}>Your data</h2>
      <p>
        This installation came from a verified Node import. Your original Node data folder was only
        read and was never modified.
      </p>
      {!summary.complete && (
        <p className="pp-banner">
          This import report is marked incomplete. Check Source paths before starting prints.
        </p>
      )}
      <dl className="pp-facts" aria-label="Import summary">
        <Fact term="Schema upgrade">
          <span className="num">{`${summary.source_schema} -> ${summary.schema}`}</span>
        </Fact>
        <Fact term="Builds">
          <span className="num">{summary.builds}</span>
        </Fact>
        <Fact term="Sources">
          <span className="num">{summary.sources}</span>
          <span className="pp-fact-detail">
            {`${summary.rebased_sources} rebased, ${summary.sources_outside} outside installation, ${summary.sources_missing} missing`}
          </span>
        </Fact>
        <Fact term="Printers">
          <span className="num">{summary.printers}</span>
        </Fact>
        <Fact term="Unmatched prints">
          <span className="num">{summary.unmatched_prints}</span>
        </Fact>
        <Fact term="Verified tables and rows">
          <span className="num">{`${summary.verified_tables} tables, ${summary.verified_rows} rows`}</span>
        </Fact>
        <Fact term="Files and size">
          <span className="num">{`${summary.files} files (${formatImportBytes(summary.bytes)})`}</span>
        </Fact>
      </dl>
    </section>
  );
}

function SharingStep({ status }: { status: FirstRunStatus }) {
  const headingId = useId();
  const detail = !status.sharing_off
    ? "Network sharing is enabled on this installation. Connected devices must sign in before opening Print Partner."
    : status.explicit_listener
      ? "Network sharing is off, and an explicit PP_LISTEN_ADDR listener is active. Every client connecting over that address must sign in with an account or API key."
      : "Network sharing is off. This server listens on loopback (127.0.0.1) only, so only this machine can connect.";
  return (
    <section aria-labelledby={headingId} className="pp-first-run-panel">
      <h2 id={headingId}>Sharing is off</h2>
      <p>{detail}</p>
      <p className="pp-muted">MCP connections always require an API key, even on loopback.</p>
      <Link to="/settings#sharing" className="pp-link">
        Review Sharing and devices in Settings
      </Link>
    </section>
  );
}

function ProbeOutcome({ result }: { result: ProbeResult }) {
  const detectedKind = result.kind ? (KIND_LABELS[result.kind] ?? result.kind) : "Unidentified";
  const capabilities =
    result.capabilities.length > 0 ? result.capabilities.join(", ") : "None reported";
  return (
    <div role="status" aria-label="Printer probe outcome" className="pp-first-run-probe-result">
      <p>{result.reason}</p>
      <dl className="pp-facts">
        <Fact term="Reachable">{result.reachable ? "Yes" : "No"}</Fact>
        <Fact term="Detected kind">{detectedKind}</Fact>
        <Fact term="Capabilities">{capabilities}</Fact>
        <Fact term="Credentials needed">
          {result.credentials_needed
            ? "Yes (enter credentials when adding this printer in Settings)"
            : "No"}
        </Fact>
      </dl>
    </div>
  );
}

function PrinterStep({ printers }: { printers: UseQueryResult<FarmPrinterList> }) {
  const headingId = useId();
  const kindId = useId();
  const addressId = useId();
  const offReasonId = useId();
  const offline = useConnection() === "offline";
  const isSignedOut = useKeptPage() !== null;
  const off = offline ? OFFLINE_REASON : isSignedOut ? "You were signed out." : null;
  const [kind, setKind] = useState<ProbeKind>("moonraker");
  const [address, setAddress] = useState("");
  const probe = useMutation({
    mutationFn: (request: { kind: ProbeKind; address: string }) =>
      writeCore("probePrinter", {}, request),
    retry: false,
  });

  const trimmedAddress = address.trim();
  const canProbe = !off && trimmedAddress.length > 0 && !probe.isPending;

  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (!canProbe) return;
    probe.mutate({ kind, address: trimmedAddress });
  };

  const configuredCount = printers.data?.printers.length ?? 0;
  const printerSummary = printers.isError ? (
    <>
      Could not load configured printers right now.{" "}
      <NextStep
        here="You can still check a printer address below or manage printers in Settings."
        later="check a printer address here or manage printers in Settings."
      />
    </>
  ) : printers.isPending ? (
    "Checking configured printers…"
  ) : configuredCount === 0 ? (
    <>
      0 printers configured yet (optional).{" "}
      <NextStep
        here="You can check a printer address below or skip this step."
        later="check a printer address here or skip this step."
      />
    </>
  ) : (
    `${configuredCount} ${configuredCount === 1 ? "printer" : "printers"} configured.`
  );

  return (
    <section aria-labelledby={headingId} className="pp-first-run-panel">
      <h2 id={headingId}>Printer probe</h2>
      <p>{printerSummary}</p>
      <p>
        Probing checks whether a printer responds and what it supports. It never saves credentials
        and never starts a print.
      </p>
      <form className="pp-first-run-probe-form" onSubmit={submit}>
        <div className="pp-fields">
          <div className="pp-field">
            <label htmlFor={kindId}>Kind</label>
            <select
              id={kindId}
              name="kind"
              value={kind}
              onChange={(event) => setKind(event.target.value as ProbeKind)}
            >
              <option value="moonraker">Moonraker</option>
              <option value="prusalink">PrusaLink</option>
            </select>
          </div>
          <div className="pp-field">
            <label htmlFor={addressId}>Address</label>
            <input
              id={addressId}
              name="address"
              type="url"
              required
              placeholder="http://printer.local"
              value={address}
              onChange={(event) => setAddress(event.target.value)}
            />
          </div>
        </div>
        <div className="pp-mutation">
          <button
            type="submit"
            className="pp-button pp-button-primary"
            aria-disabled={!canProbe || undefined}
            aria-describedby={off ? offReasonId : undefined}
          >
            {probe.isPending ? "Checking address…" : "Check address"}
          </button>
          {off && (
            <span id={offReasonId} className="pp-mutation-reason">
              {off}
            </span>
          )}
        </div>
      </form>
      {probe.isError && (
        <div role="alert" className="pp-banner" data-kind="error">
          <p>{reason(probe.error instanceof Error ? probe.error : new Error(String(probe.error)))}</p>
        </div>
      )}
      {probe.data && <ProbeOutcome result={probe.data} />}
      <Link to="/settings#printers" className="pp-link">
        Add a printer in Settings
      </Link>
    </section>
  );
}

function PlateStep({
  derived,
  sources,
  builds,
}: {
  derived: DerivedFirstRunState;
  sources: UseQueryResult<SourceList>;
  builds: UseQueryResult<ProfileList>;
}) {
  const headingId = useId();
  const stepsId = useId();
  const { sourceCount, buildCount, firstBuildId, firstBuildName, complete } = derived.plate;
  return (
    <section aria-labelledby={headingId} className="pp-first-run-panel">
      <h2 id={headingId}>First plate</h2>
      {complete && <p className="pp-first-run-ready">Your library is ready.</p>}
      <dl className="pp-facts" aria-label="Library readiness">
        <Fact term="Library">
          {sources.isError ? (
            <>
              <span>Could not load Sources.</span>{" "}
              <Link to="/library" className="pp-link">
                Open Library
              </Link>
            </>
          ) : sources.isPending ? (
            <>
              <span>Checking Sources…</span>{" "}
              <Link to="/library" className="pp-link">
                Open Library
              </Link>
            </>
          ) : (
            <>
              <span className="num">
                {`${sourceCount} ${sourceCount === 1 ? "Source" : "Sources"}`}
              </span>{" "}
              <Link to="/library" className="pp-link">
                {sourceCount === 0 ? "Add a Source in Library" : "Open Library"}
              </Link>
            </>
          )}
        </Fact>
        <Fact term="Builds">
          {builds.isError ? (
            <>
              <span>Could not load Builds.</span>{" "}
              <Link to="/builds" className="pp-link">
                Open Builds
              </Link>
            </>
          ) : builds.isPending ? (
            <>
              <span>Checking Builds…</span>{" "}
              <Link to="/builds" className="pp-link">
                Open Builds
              </Link>
            </>
          ) : buildCount === 0 ? (
            <>
              <span className="num">0 Builds</span>{" "}
              <Link to="/builds" className="pp-link">
                Create a Build in Builds
              </Link>
            </>
          ) : (
            <>
              <span className="num">{`${buildCount} ${buildCount === 1 ? "Build" : "Builds"}`}</span>{" "}
              {firstBuildId !== null && (
                <>
                  <Link to={`/builds/${firstBuildId}`} className="pp-link">
                    {`Open ${firstBuildName ?? `Build ${firstBuildId}`}`}
                  </Link>{" "}
                </>
              )}
              <Link to="/builds" className="pp-link">
                View Builds
              </Link>
            </>
          )}
        </Fact>
      </dl>
      <h3 id={stepsId}>Your first Build</h3>
      <ol aria-labelledby={stepsId}>
        {FIRST_BUILD_STEPS.map((step) => (
          <li key={step}>{step}</li>
        ))}
      </ol>
    </section>
  );
}

function StepPanel({
  activeStep,
  status,
  derived,
  sources,
  builds,
  printers,
}: {
  activeStep: FirstRunStepId;
  status: FirstRunStatus;
  derived: DerivedFirstRunState;
  sources: UseQueryResult<SourceList>;
  builds: UseQueryResult<ProfileList>;
  printers: UseQueryResult<FarmPrinterList>;
}) {
  switch (activeStep) {
    case "data":
      return <DataStep status={status} />;
    case "sharing":
      return <SharingStep status={status} />;
    case "printer":
      return <PrinterStep printers={printers} />;
    case "plate":
      return <PlateStep derived={derived} sources={sources} builds={builds} />;
  }
}

function WizardBody({
  status,
  activeStep,
  selectStep,
  sources,
  builds,
  printers,
}: {
  status: FirstRunStatus;
  activeStep: FirstRunStepId;
  selectStep: (step: FirstRunStepId) => void;
  sources: UseQueryResult<SourceList>;
  builds: UseQueryResult<ProfileList>;
  printers: UseQueryResult<FarmPrinterList>;
}) {
  const derived = deriveFirstRunState({
    status,
    sources: sources.data?.sources,
    builds: builds.data?.profiles,
    printers: printers.data?.printers,
  });
  const stepIndex = FIRST_RUN_STEPS.findIndex((step) => step.id === activeStep);
  const prevStep = stepIndex > 0 ? FIRST_RUN_STEPS[stepIndex - 1] : null;
  const nextStep =
    stepIndex >= 0 && stepIndex < FIRST_RUN_STEPS.length - 1
      ? FIRST_RUN_STEPS[stepIndex + 1]
      : null;

  return (
    <>
      <nav aria-label="First-run steps">
        <ol className="pp-first-run-steps">
          {FIRST_RUN_STEPS.map((step, index) => {
            const current = step.id === activeStep;
            const stepState = derived.steps[step.id];
            return (
              <li key={step.id}>
                <button
                  type="button"
                  className="pp-first-run-step"
                  aria-current={current ? "step" : undefined}
                  onClick={() => selectStep(step.id)}
                >
                  <span className="pp-first-run-step-label">
                    <span className="num">{index + 1}.</span>
                    <span>{step.title}</span>
                  </span>
                  <span className="pp-first-run-step-status">{stepState.statusLabel}</span>
                </button>
              </li>
            );
          })}
        </ol>
      </nav>
      <StepPanel
        activeStep={activeStep}
        status={status}
        derived={derived}
        sources={sources}
        builds={builds}
        printers={printers}
      />
      <div className="pp-first-run-footer">
        <button
          type="button"
          className="pp-button"
          disabled={!prevStep}
          onClick={() => prevStep && selectStep(prevStep.id)}
        >
          Back
        </button>
        {nextStep ? (
          <button
            type="button"
            className="pp-button pp-button-primary"
            onClick={() => selectStep(nextStep.id)}
          >
            {`Next: ${nextStep.title}`}
          </button>
        ) : (
          <Link to="/today" className="pp-button pp-button-primary">
            Open Today
          </Link>
        )}
        <Link to="/today" className="pp-button">
          Skip to Today
        </Link>
      </div>
    </>
  );
}

/**
 * Authenticated `/first-run` 4-step setup wizard. Step states are derived strictly from live
 * backend and library reads with zero stored preferences and zero automatic mutations.
 */
export function FirstRunScreen() {
  const connection = useConnection();
  const [searchParams, setSearchParams] = useSearchParams();
  const activeStep = parseFirstRunStep(searchParams.get("step"));
  const firstRun = useQuery(firstRunQuery);
  const sources = useQuery({ ...sourcesQuery, retry: false });
  const builds = useQuery({ ...buildsQuery, retry: false });
  const printers = useQuery(firstRunPrintersQuery);

  const selectStep = (step: FirstRunStepId) => {
    const next = new URLSearchParams(searchParams);
    next.set("step", step);
    setSearchParams(next);
  };

  return (
    <ScreenTemplate
      title="First-run setup"
      state={queryScreenState(firstRun, connection)}
      renderData={(status) => (
        <WizardBody
          status={status}
          activeStep={activeStep}
          selectStep={selectStep}
          sources={sources}
          builds={builds}
          printers={printers}
        />
      )}
      empty={{ message: "" }}
    />
  );
}
