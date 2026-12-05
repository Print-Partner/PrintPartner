import { useQuery } from "@tanstack/react-query";
import { Link } from "react-router";
import { buildsQuery } from "../core/builds";
import { sourcesQuery } from "../core/sources";
import { firstRunQuery } from "./firstRun";

/**
 * First-run banner rendered on an empty Today screen when the installation started fresh with
 * no Sources or Builds yet, or started from a verified Node import.
 */
export function FirstRunPrompt() {
  const firstRun = useQuery(firstRunQuery);
  const sources = useQuery({ ...sourcesQuery, retry: false });
  const builds = useQuery({ ...buildsQuery, retry: false });

  if (!firstRun.isSuccess) return null;

  const status = firstRun.data;
  const imported = status.data_state === "imported";
  const emptyLibrary =
    sources.isSuccess &&
    builds.isSuccess &&
    sources.data.sources.length === 0 &&
    builds.data.profiles.length === 0;

  if (!imported && !emptyLibrary) return null;

  const summary = status.import_summary;
  const folderSummary =
    imported && summary
      ? `Imported Node installation (${summary.builds} Builds, ${summary.sources} Sources, ${summary.printers} printers).`
      : imported
        ? "Imported Node installation."
        : "Fresh Rust data folder with no Sources or Builds yet.";

  const sharingSummary = !status.sharing_off
    ? "Network sharing is enabled."
    : status.explicit_listener
      ? "Network sharing is off; explicit listener requires sign-in."
      : "Network sharing is off (loopback only).";

  return (
    <section aria-label="First-run setup" className="pp-banner pp-first-run-prompt">
      <h2 className="pp-first-run-prompt-title">First-run setup</h2>
      <p>{folderSummary}</p>
      <p>{sharingSummary}</p>
      <Link to="/first-run" className="pp-button pp-button-primary">
        Open first-run setup
      </Link>
    </section>
  );
}
