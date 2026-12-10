import type { ProfileList, ProfileSummary } from "@print-partner/rust-client";
import type { QueryClient } from "@tanstack/react-query";
import { buildsQuery } from "../core/builds";
import { CoreError } from "../core/client";
import { RequestContractError, writeCore } from "../core/rust";
import type { BuildData } from "./BuildWorkspace";

const NAME_REQUIRED = "Enter a Build name. A name of only spaces is not a name.";

const nameTaken = (name: string) =>
  `Another Build is already named “${name}”. Choose a different name.`;

/**
 * Why `typed` cannot rename the Build `id`, or null when it can. The core trims the name with
 * JavaScript's whitespace rules and compares it exactly against every other Build's name, so
 * this does too. `builds` is the cached Builds list, when one is loaded; the core checks again.
 */
export function renameRefusal(
  typed: string,
  id: number,
  builds: readonly ProfileSummary[] | undefined,
): string | null {
  const name = typed.trim();
  if (name === "") return NAME_REQUIRED;
  const taken = builds?.some((build) => build.id !== id && build.name === name);
  return taken ? nameTaken(name) : null;
}

/** The Builds the cache holds, or undefined when no list is loaded. */
export function cachedBuilds(client: QueryClient): ProfileSummary[] | undefined {
  return client.getQueryData<ProfileList>(buildsQuery.queryKey)?.profiles;
}

/** A failed rename in the UI's words. The core still says "Profile" for a Build. */
export function renameFailureText(error: unknown, name: string): string {
  if (error instanceof CoreError) {
    if (error.code === "duplicate_build_name") return nameTaken(name);
    if (error.status === 400 && error.detail?.startsWith("Profile name is")) return NAME_REQUIRED;
    if (error.status === 404) return "This Build no longer exists.";
  }
  if (error instanceof RequestContractError) return error.message;
  const detail = error instanceof Error ? error.message : String(error);
  return `Could not rename the Build: ${detail}`;
}

/**
 * Renames the Build `id` to the trimmed `name` with one `renameBuild` write, then shows the new
 * name everywhere at once: the Build's own read and the Builds list take the answer, and every
 * other core read that names Builds (Queue chips, Today, Board, History) refetches.
 */
export async function renameBuild(
  client: QueryClient,
  id: number,
  name: string,
): Promise<ProfileSummary> {
  const renamed = await writeCore("renameBuild", { id }, { name: name.trim() });
  client.setQueryData<BuildData>(["core", "build", id], (data) =>
    data ? { ...data, build: renamed } : data,
  );
  client.setQueryData<ProfileList>(buildsQuery.queryKey, (list) =>
    list ? { profiles: list.profiles.map((build) => (build.id === id ? renamed : build)) } : list,
  );
  void client.invalidateQueries({ queryKey: ["core"] });
  return renamed;
}
