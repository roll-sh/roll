import type { WorkspaceProject } from "@/lib/workspace-api";
import { useWorkspace } from "@/lib/workspace-store";

/**
 * Whether apps run here at all. Where they don't, a project may still hold cards of some from before:
 * nothing asks about those, and nothing speaks of deploys, alerts or shells. Undefined until it's known.
 */
export function useRuns(): boolean | undefined {
  const { status, off } = useWorkspace();
  return status === "ready" ? !off?.has("service") : undefined;
}
/** Whether the project has an app that runs here. */
export const useHasApps = (project: WorkspaceProject) => !!useRuns() && project.resources.some((r) => r.kind === "service");
/** What's on the canvas, without the cards of what's off here. */
export function useOn(project: WorkspaceProject) {
  const { off } = useWorkspace();
  return off?.size ? project.resources.filter((r) => !off.has(r.kind)) : project.resources;
}
