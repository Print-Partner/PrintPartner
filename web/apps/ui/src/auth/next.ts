import { matchRoutes, type RouteObject } from "react-router";
import { isSameOriginPath } from "../core/client";

/** Where the app goes after sign-in or setup when no usable `next` was given. */
export const HOME = "/today";
export const SIGN_IN = "/login";
export const SETUP = "/setup";
export const FORGOT_PASSWORD = "/forgot-password";
export const RESET_PASSWORD = "/reset-password";

const BASE = "http://ui.invalid";

/** Public account screens are never post-sign-in destinations. */
export const isAuthPath = (pathname: string) =>
  [SIGN_IN, SETUP, FORGOT_PASSWORD, RESET_PASSWORD].includes(
    pathname.toLowerCase().replace(/\/+$/, ""),
  );

/**
 * `pathname` as the core serves it. Signing in loads the page afresh, and the core knows only the
 * exact lower-case paths (`is_replacement_client_path` in pp-gateway), while the router also takes
 * `/Settings/`. The page's own words come from its route, and an ID stays as it was given.
 */
function servedPath(pathname: string, matched: RouteObject[]): string {
  const given = pathname.split("/").filter(Boolean);
  const known = matched.flatMap(({ path }) => path?.split("/").filter(Boolean) ?? []);
  return `/${known.map((word, at) => (word.startsWith(":") ? given[at] : word)).join("/")}`;
}

/**
 * The page to open after sign-in: `raw` when it is a same-origin path to a screen this
 * UI knows, otherwise Today. Anything else, such as `//host`, a full URL or an unknown
 * path, is ignored rather than followed. The check runs on the parsed path too, since
 * parsing turns `/.//` into `//`.
 */
export function nextPath(raw: string | null, routes: RouteObject[]): string {
  if (!raw || !isSameOriginPath(raw) || raw.includes("\\")) return HOME;
  let url: URL;
  try {
    url = new URL(raw, BASE);
  } catch {
    return HOME;
  }
  if (url.origin !== BASE || !isSameOriginPath(url.pathname)) return HOME;
  const matched = matchRoutes(routes, url.pathname)?.map(({ route }) => route) ?? [];
  const leaf = matched.at(-1);
  if (!leaf || leaf.path === "*" || (leaf.path && isAuthPath(leaf.path))) return HOME;
  const pathname = servedPath(url.pathname, matched);
  // The core takes a dot for a file name.
  return pathname.includes(".") ? HOME : `${pathname}${url.search}${url.hash}`;
}

export function withNext(pathname: string, next?: string): string {
  return next ? `${pathname}?${new URLSearchParams({ next })}` : pathname;
}

/** The sign-in screen's address that returns to this page afterwards. */
export function signInFor({
  pathname,
  search = "",
  hash = "",
}: {
  pathname: string;
  search?: string;
  hash?: string;
}): string {
  if (pathname === "/" || isAuthPath(pathname)) return SIGN_IN;
  return withNext(SIGN_IN, `${pathname}${search}${hash}`);
}
