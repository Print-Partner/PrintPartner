import { refuseEnded } from "./client";

/**
 * Starts a browser download of `href`, saved under the core's name for the file unless `name` is
 * given. The session cookie authenticates a same-origin GET, so once this page's session has ended
 * it could be the next one's: then nothing starts.
 */
export function startDownload(href: string, name = ""): void {
  refuseEnded(href);
  const anchor = document.createElement("a");
  anchor.href = href;
  anchor.download = name;
  anchor.hidden = true;
  document.body.append(anchor);
  anchor.click();
  anchor.remove();
}
