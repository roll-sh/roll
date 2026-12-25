import { resourceKey, stands } from "@/lib/resource-key";
import type { WorkspaceProject } from "@/lib/workspace-api";
import type { ResourceView } from "@/lib/workspace-resources";

type Where = {
  /** The project whose canvas has it: the one it's at home in, else one this person sees. */
  project?: string;
  card: string;
  /** On no canvas: what its product says of it. */
  view?: ResourceView;
  /** What was asked for is a branch, and opens inside what it was made from. */
  branch?: string;
};
/** Where a card's page is now. Nothing for what isn't there and for what this person can't see: the two look the same. */
export function whereIs(card: string, projects: readonly Pick<WorkspaceProject, "id" | "resources">[], inventory: ReadonlyMap<string, ResourceView>): Where | undefined {
  let found: Where | undefined;
  // From a branch up to what it was made from.
  for (let at = card, steps = 0; at && steps < 100; steps++) {
    const key = at;
    const view = inventory.get(key);
    const branch = key === card ? undefined : card.slice(card.indexOf(":") + 1);
    const has = projects.filter((p) => p.resources.some((r) => resourceKey(r) === key && stands(r)));
    const project = has.find((p) => p.resources.some((r) => resourceKey(r) === key && r.home === "here")) ?? has[0] ?? projects.find((p) => p.id === view?.project);
    if (project) return { project: project.id, card: key, branch };
    if (view) found = { card: key, view, branch };
    at = view?.parent ? `${view.kind}:${view.parent}` : "";
  }
  return found;
}
