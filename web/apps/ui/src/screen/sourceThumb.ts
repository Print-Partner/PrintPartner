import { routePath, type SourceFileList } from "@print-partner/rust-client";
import { readCore } from "../core/rust";

export type SourceFile = SourceFileList["files"][number];

export function sourceFilesQuery(sourceId: number) {
  return {
    queryKey: ["core", "sources", sourceId, "files"] as const,
    queryFn: ({ signal }: { signal: AbortSignal }) =>
      readCore("listSourceFiles", { id: sourceId }, signal),
  };
}

/** PNG for one STL, beside `listSourceFiles` on the same Source. */
export function thumbnailUrl(sourceId: number, path: string): string {
  const files = routePath("listSourceFiles", { id: sourceId });
  return `${files.slice(0, -"files".length)}thumbnail?path=${encodeURIComponent(path)}`;
}

/** True when any pixel of `element` is inside the viewport. */
export function isInView(element: Element): boolean {
  const box = element.getBoundingClientRect();
  const view = element.ownerDocument.defaultView;
  const height = view?.innerHeight ?? 0;
  const width = view?.innerWidth ?? 0;
  return (
    box.width > 0 &&
    box.height > 0 &&
    box.bottom > 0 &&
    box.right > 0 &&
    box.top < height &&
    box.left < width
  );
}

/** The first STL in a `listSourceFiles` list. That route sorts by path. */
export function firstStlPath(files: readonly { path: string; kind: string }[]): string | null {
  return files.find((file) => file.kind === "stl")?.path ?? null;
}

export function fileName(path: string): string {
  const slash = path.lastIndexOf("/");
  return slash === -1 ? path : path.slice(slash + 1);
}

/** Whole bytes under 1024, then KB, then MB, in steps of 1024. */
export function fileSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  const scaled = (value: number, name: string) => {
    const shown = value >= 10 ? Math.round(value) : Math.round(value * 10) / 10;
    return `${shown} ${name}`;
  };
  const kb = bytes / 1024;
  if (kb < 1024) return scaled(kb, "KB");
  return scaled(kb / 1024, "MB");
}
