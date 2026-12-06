import type { ProfileLayers } from "@print-partner/rust-client";
import { isStepPath } from "../screen/StepPartTree";
import type { SourceFile } from "../screen/sourceThumb";

export interface AttachedSource {
  id: number;
  name: string;
  roles: readonly string[];
}

/** Each distinct Source referenced by a Build's layers, in layer order. */
export function attachedSourcesInLayerOrder(
  layers: ProfileLayers["layers"],
): AttachedSource[] {
  const byId = new Map<number, { id: number; name: string; roles: string[] }>();
  const ordered: { id: number; name: string; roles: string[] }[] = [];
  const sorted = [...layers].sort((a, b) => a.layer_order - b.layer_order || a.id - b.id);
  for (const layer of sorted) {
    if (layer.project_id == null) continue;
    let entry = byId.get(layer.project_id);
    if (!entry) {
      entry = {
        id: layer.project_id,
        name: layer.project_name ?? "Source",
        roles: [],
      };
      byId.set(layer.project_id, entry);
      ordered.push(entry);
    }
    if (!entry.roles.includes(layer.layer_type)) {
      entry.roles.push(layer.layer_type);
    }
  }
  return ordered;
}

/** STEP and STP files from a Source revision's file list. */
export function stepFilesOf(files: readonly SourceFile[]): SourceFile[] {
  return files.filter((file) => isStepPath(file.path));
}
