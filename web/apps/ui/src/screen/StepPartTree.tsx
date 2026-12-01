import type { StepPartTree as PartTree } from "@print-partner/rust-client";
import { useQuery } from "@tanstack/react-query";
import { useId, useState } from "react";
import { readCore } from "../core/rust";
import { fileName } from "./sourceThumb";

type StepPart = PartTree["parts"][number];
type Failure = NonNullable<PartTree["failure"]>;

/** How often an open STEP file is asked about while it waits or converts. */
export const STEP_POLL_MS = 1000;

/** True for a path the Rust route opens as a STEP file. */
export function isStepPath(path: string): boolean {
  return /\.(step|stp)$/i.test(path);
}

export function stepPartTreeQuery(sourceId: number, path: string) {
  return {
    queryKey: ["core", "sources", sourceId, "step", path] as const,
    queryFn: ({ signal }: { signal: AbortSignal }) =>
      readCore("readStepPartTree", { id: sourceId }, signal, { path }),
  };
}

const FAILURES: Record<Failure, string> = {
  not_step: "This file is not a STEP file.",
  malformed: "This STEP file is incomplete, malformed, or unsupported.",
  no_products: "This STEP file has no assembly structure.",
  too_large: "This assembly has too many parts or levels to show.",
  cycle: "This assembly contains itself.",
  unreadable: "The file could not be read.",
  cache_unwritable: "The part tree could not be saved.",
};

export interface PartNode {
  id: number;
  part: StepPart;
  children: PartNode[];
}

export interface FilteredPartTree {
  nodes: PartNode[];
  matchedCount: number;
}

/** Rebuilds the nesting from the route's depth-first list: each part's children follow it one level deeper. */
export function nestParts(parts: readonly StepPart[]): PartNode[] {
  const roots: PartNode[] = [];
  const path: PartNode[] = [];
  for (const [id, part] of parts.entries()) {
    const node: PartNode = { id, part, children: [] };
    path.length = Math.min(path.length, part.depth);
    const parent = part.depth > 0 ? path[part.depth - 1] : undefined;
    (parent ? parent.children : roots).push(node);
    path[part.depth] = node;
  }
  return roots;
}

function countPartNodes(nodes: readonly PartNode[]): number {
  let count = 0;
  for (const node of nodes) {
    count += 1 + countPartNodes(node.children);
  }
  return count;
}

/** Filters a nested part tree by name, product ID, or instance while keeping matching subtrees' ancestors. */
export function filterPartTree(nodes: readonly PartNode[], rawQuery: string): FilteredPartTree {
  const needle = rawQuery.trim().toLowerCase();
  if (needle === "") {
    return { nodes: [...nodes], matchedCount: countPartNodes(nodes) };
  }
  let matchedCount = 0;
  const visit = (items: readonly PartNode[]): PartNode[] => {
    const kept: PartNode[] = [];
    for (const node of items) {
      const children = visit(node.children);
      const matchesSelf =
        node.part.name.toLowerCase().includes(needle) ||
        node.part.product_id.toLowerCase().includes(needle) ||
        (node.part.instance ?? "").toLowerCase().includes(needle);
      if (matchesSelf) matchedCount += 1;
      if (matchesSelf || children.length > 0) {
        kept.push({ id: node.id, part: node.part, children });
      }
    }
    return kept;
  };
  return { nodes: visit(nodes), matchedCount };
}

/**
 * The part tree of one STEP file. Rust converts the file once in the
 * background and caches the tree; this view only reads that answer, asking
 * again while the file is queued or converting.
 */
export function StepPartTree({
  sourceId,
  path,
  searchable = false,
}: {
  sourceId: number;
  path: string;
  searchable?: boolean;
}) {
  const [filter, setFilter] = useState("");
  const filterId = useId();
  const query = useQuery({
    ...stepPartTreeQuery(sourceId, path),
    retry: false,
    refetchOnReconnect: false,
    refetchInterval: (current) => {
      if (current.state.status === "error") return false;
      const state = current.state.data?.state;
      return state === "queued" || state === "converting" ? STEP_POLL_MS : false;
    },
  });
  if (query.isError) {
    return (
      <div role="alert" className="pp-banner" data-kind="error">
        <p>Could not open this STEP file.</p>
        <p className="pp-banner-detail">{query.error.message}</p>
        <button type="button" className="pp-button" onClick={() => void query.refetch()}>
          Retry
        </button>
      </div>
    );
  }
  const tree = query.data;
  if (!tree) {
    return (
      <p role="status" aria-busy="true">
        Opening…
      </p>
    );
  }
  switch (tree.state) {
    case "queued":
      return (
        <p role="status" aria-busy="true" data-state="queued">
          Queued for conversion.
        </p>
      );
    case "converting":
      return (
        <p role="status" aria-busy="true" data-state="converting">
          Converting…
        </p>
      );
    case "failed":
      return (
        <div role="alert" className="pp-banner" data-kind="error" data-state="failed">
          <p>Conversion failed.</p>
          <p className="pp-banner-detail">
            {tree.failure ? FAILURES[tree.failure] : "The file could not be converted."}
          </p>
        </div>
      );
    case "done": {
      const nested = nestParts(tree.parts);
      const trimmedFilter = filter.trim();
      const filtered = searchable && trimmedFilter !== "" ? filterPartTree(nested, trimmedFilter) : null;
      return (
        <div data-state="done">
          <div className="pp-step-meta">
            <p role="status">
              {tree.parts.length === 1 ? "1 part" : `${tree.parts.length} parts`}
            </p>
            {tree.sha256 && (
              <p className="pp-fact-detail">
                SHA-256 <code className="pp-digest num">{tree.sha256.slice(0, 12)}</code>
              </p>
            )}
          </div>
          {searchable && tree.parts.length > 0 && (
            <div className="pp-field pp-step-filter">
              <label htmlFor={filterId}>Filter parts in {fileName(path)}</label>
              <input
                id={filterId}
                type="search"
                value={filter}
                placeholder="Part name, ID, or instance"
                onChange={(event) => setFilter(event.target.value)}
              />
            </div>
          )}
          {filtered && (
            <p role="status">
              {filtered.matchedCount === 0
                ? `No parts match “${trimmedFilter}”.`
                : `${filtered.matchedCount} of ${tree.parts.length} parts match.`}
            </p>
          )}
          {(!filtered || filtered.matchedCount > 0) && (
            <PartList nodes={filtered ? filtered.nodes : nested} label={`Parts of ${path}`} />
          )}
        </div>
      );
    }
  }
}

function PartList({ nodes, label }: { nodes: PartNode[]; label?: string }) {
  return (
    <ul className={label ? "pp-step-tree" : undefined} aria-label={label}>
      {nodes.map((node) => {
        const title = node.part.name || node.part.product_id;
        return (
          <li key={node.id}>
            {title}
            {node.part.instance && node.part.instance !== title && (
              <span className="pp-banner-detail"> ({node.part.instance})</span>
            )}
            {node.children.length > 0 && <PartList nodes={node.children} />}
          </li>
        );
      })}
    </ul>
  );
}
