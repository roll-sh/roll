import { useSession } from "./accounts-session";
import { inOrder, useArranged } from "./arrange";
import { ownerOf, projectOn, useDesk } from "./desks";
import { useOrgs, whoseProject, type Whose } from "./org-scope";
import type { WorkspaceProject } from "./workspace-api";
import { useWorkspace } from "./workspace-store";

export interface ListedProject {
  project: WorkspaceProject;
  /** Whose it is, when it isn't the desk's own. */
  whose: Whose | null;
}

/**
 * The desk's projects (`lib/desks.ts`), in the order the sidebar shows: where they dragged each one.
 * `list` names the order (`arrange`), one for each desk.
 */
export function useProjectList(): { list: string; placed: boolean; projects: ListedProject[] } {
  const ws = useWorkspace();
  const orgs = useOrgs();
  const session = useSession();
  const desk = useDesk();
  const me = session.status === "signed_in" ? session.user : null;
  const list = `projects:${desk.id}`;
  const placed = useArranged(list);
  const here = ws.projects.filter((p) => projectOn(desk, p, orgs));
  const scope = ownerOf(desk, orgs.orgs);
  return { list, placed: placed.length > 0, projects: inOrder(here, placed, (p) => p.id).map((project) => ({ project, whose: whoseProject(project, { orgs: orgs.orgs, scope }, me) })) };
}
