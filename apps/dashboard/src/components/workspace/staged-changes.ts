import { resourceKey } from "@/lib/resource-key";
import type { WorkspaceProject } from "@/lib/workspace-api";
import type { WorkspaceState } from "@/lib/workspace-store";

/** An app's environment with something the live one doesn't run with. */
export type Change = { service: string; name: string; env: string };

export function stagedChanges(ws: Pick<WorkspaceState, "inventory">, project: Pick<WorkspaceProject, "resources">): Change[] {
  return project.resources.flatMap((r) => {
    const v = ws.inventory.get(resourceKey(r));
    return v?.kind === "service" ? (v.toDeploy ?? []).map((env) => ({ service: v.ref, name: v.name, env })) : [];
  });
}
