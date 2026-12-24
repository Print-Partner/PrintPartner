import { fetchCore } from "../core/client";

/**
 * Downloads one export in two steps, so the page never holds the file:
 * 1. Request it with `fetchCore`. A refusal throws a `CoreError` (a 401 also opens sign-in)
 *    and nothing is saved. On success, abort without reading the body.
 * 2. Start a browser download of the same path. The session cookie authenticates a
 *    same-origin GET, and the browser saves the file under the server's filename.
 * The core builds the file twice for one download; the product contract accepts that cost.
 */
export async function downloadCoreFile(path: string): Promise<void> {
  const controller = new AbortController();
  await fetchCore(path, { headers: { accept: "*/*" }, signal: controller.signal });
  controller.abort();
  const anchor = document.createElement("a");
  anchor.href = path;
  anchor.download = "";
  anchor.hidden = true;
  document.body.append(anchor);
  anchor.click();
  anchor.remove();
}

/** Why the core cannot read a Source file of the accepted Plan, by its reason code. */
export const FILE_REASONS: Readonly<Record<string, string>> = {
  missing: "is missing",
  digest_mismatch: "changed since the Plan was accepted",
  empty: "is empty",
  symlink: "is a link, not a file",
  not_file: "is not a file",
  ambiguous_case: "matches more than one file when case is ignored",
  unsafe_path: "has a path outside its Source",
  io_error: "could not be read",
};
