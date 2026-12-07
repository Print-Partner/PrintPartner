// @vitest-environment node
import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { build } from "vite";
import { describe, expect, it } from "vitest";

const UI_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const THREE_MODULE_PATTERN = /(?:^|[\\/])node_modules[\\/](?:three|@react-three)(?:[\\/]|$)/i;
const THREE_CODE_MARKER = /\bWebGLRenderer\b/;

interface BundleChunk {
  readonly fileName: string;
  readonly isEntry: boolean;
  readonly imports: readonly string[];
  readonly dynamicImports: readonly string[];
  readonly moduleIds: readonly string[];
  readonly code: string;
}

interface ThreeLeak {
  readonly chunk: string;
  readonly reason: string;
}

function initialImportGraph(chunks: readonly BundleChunk[]): BundleChunk[] {
  const byFile = new Map(chunks.map((chunk) => [chunk.fileName, chunk]));
  const visited = new Set<string>();
  const ordered: BundleChunk[] = [];

  const visit = (fileName: string) => {
    if (visited.has(fileName)) return;
    visited.add(fileName);
    const chunk = byFile.get(fileName);
    if (!chunk) return;
    ordered.push(chunk);
    for (const imported of chunk.imports) visit(imported);
  };

  for (const chunk of chunks) {
    if (chunk.isEntry) visit(chunk.fileName);
  }
  return ordered;
}

function findInitialThreeLeaks(chunks: readonly BundleChunk[]): ThreeLeak[] {
  const leaks: ThreeLeak[] = [];
  for (const chunk of initialImportGraph(chunks)) {
    const threeModule = chunk.moduleIds.find((id) => THREE_MODULE_PATTERN.test(id));
    if (threeModule) {
      leaks.push({ chunk: chunk.fileName, reason: `module ${threeModule}` });
    }
    if (THREE_CODE_MARKER.test(chunk.code)) {
      leaks.push({ chunk: chunk.fileName, reason: "contains WebGLRenderer" });
    }
  }
  return leaks;
}

describe("initial bundle import graph (GTK-04)", { timeout: 60_000 }, () => {
  it("catches Three.js in an entry or static import, while allowing dynamic-only chunks", () => {
    const entryWithThree: BundleChunk[] = [
      {
        fileName: "assets/index.js",
        isEntry: true,
        imports: ["assets/vendor.js"],
        dynamicImports: [],
        moduleIds: ["/src/main.tsx"],
        code: "console.log('entry');",
      },
      {
        fileName: "assets/vendor.js",
        isEntry: false,
        imports: [],
        dynamicImports: [],
        moduleIds: ["/web/node_modules/three/build/three.module.js"],
        code: "export class WebGLRenderer {}",
      },
    ];
    expect(findInitialThreeLeaks(entryWithThree)).toEqual([
      { chunk: "assets/vendor.js", reason: "module /web/node_modules/three/build/three.module.js" },
      { chunk: "assets/vendor.js", reason: "contains WebGLRenderer" },
    ]);

    const dynamicOnlyThree: BundleChunk[] = [
      {
        fileName: "assets/index.js",
        isEntry: true,
        imports: [],
        dynamicImports: ["assets/lazy-3d.js"],
        moduleIds: ["/src/main.tsx"],
        code: "export const load3d = () => import('./lazy-3d.js');",
      },
      {
        fileName: "assets/lazy-3d.js",
        isEntry: false,
        imports: [],
        dynamicImports: [],
        moduleIds: ["/web/node_modules/three/build/three.module.js"],
        code: "export class WebGLRenderer {}",
      },
    ];
    expect(findInitialThreeLeaks(dynamicOnlyThree)).toEqual([]);
  });

  it("does not depend on three in package.json", () => {
    const pkg = JSON.parse(readFileSync(path.join(UI_ROOT, "package.json"), "utf8")) as {
      dependencies?: Record<string, string>;
      optionalDependencies?: Record<string, string>;
    };
    expect(pkg.dependencies?.three).toBeUndefined();
    expect(pkg.optionalDependencies?.three).toBeUndefined();
  });

  it("excludes Three.js from the real Vite production build initial import graph", async () => {
    const built = await build({
      configFile: path.join(UI_ROOT, "vite.config.ts"),
      root: UI_ROOT,
      logLevel: "silent",
      build: { write: false },
    });
    const outputs = Array.isArray(built) ? built : "output" in built ? [built] : [];
    const chunks: BundleChunk[] = outputs.flatMap((output) =>
      output.output
        .filter(
          (item): item is Extract<(typeof output.output)[number], { type: "chunk" }> =>
            item.type === "chunk",
        )
        .map((chunk) => ({
          fileName: chunk.fileName,
          isEntry: chunk.isEntry,
          imports: chunk.imports,
          dynamicImports: chunk.dynamicImports,
          moduleIds: Object.keys(chunk.modules),
          code: chunk.code,
        })),
    );

    const initial = initialImportGraph(chunks);
    expect(initial.length).toBeGreaterThan(0);
    expect(initial.some((chunk) => chunk.isEntry)).toBe(true);
    expect(findInitialThreeLeaks(chunks)).toEqual([]);
  });
});
