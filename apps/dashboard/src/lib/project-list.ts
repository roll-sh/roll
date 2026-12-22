import { useSession } from "./accounts-session";
import { inOrder, useArranged } from "./arrange";
import { projectInScope, useOrgs, whoseProject, type Whose } from "./org-scope";
import type { WorkspaceProject } from "./workspace-api";
import { useWorkspace } from "./workspace-store";

export interface ListedProject {
  project: WorkspaceProject;
  /** Whose it is, when it isn't the context's own. */
  whose: Whose | null;
}

/**
 * Every project the viewer reaches, in the order the sidebar and Home both show: where they dragged
 * each one, and until they do, the context's own first and then the rest. `list` names the order
 * (`arrange`), one for each context.
 */
export function useProjectList(): { list: string; placed: boolean; projects: ListedProject[] } {
  const ws = useWorkspace();
  const orgs = useOrgs();
  const session = useSession();
  const me = session.status === "signed_in" ? session.user : null;
  const list = `projects:${orgs.scope}`;
  const placed = useArranged(list);
  const own = (p: WorkspaceProject) => projectInScope(p, orgs.scope);
  const natural = [...ws.projects.filter(own), ...ws.projects.filter((p) => !own(p))];
  return { list, placed: placed.length > 0, projects: inOrder(natural, placed, (p) => p.id).map((project) => ({ project, whose: whoseProject(project, orgs, me) })) };
}
