import { useKnown } from "@/lib/known";
import { workspaceApi, type Member, type WorkspaceProject } from "@/lib/workspace-api";
import { openTeam } from "../workspace/team/open";
import { useOpenCard } from "./open";
import type { Environment } from "./page";

const lists = new Intl.ListFormat("en-US", { type: "disjunction" });
/** Where only the people who run this roll get in. Of something in no project nobody has a role. */
export const noRole = ({ id, name }: WorkspaceProject) => (id ? ` Your role in ${name} doesn't change that.` : "");
/** Whom to ask for what only admins do: "Ask Maya or Lee." Nothing while that isn't known. Where a role for a while can be asked for, that's there too. */
export function AskAdmins({ environment }: { environment?: Environment }) {
  const { project, can } = useOpenCard();
  const { ask } = can.in(environment);
  return <Admins project={project} role={ask.change || ask.contents || ask.manage ? (from) => openTeam({ what: "role" }, from) : undefined} />;
}
/** The same where no card is open. `role` opens the ask for a role for a while. */
export function Admins({ project, role, className = "rp-ask" }: { project: WorkspaceProject; role?: (from: HTMLElement) => void; /** Of its button. */ className?: string }) {
  const { value } = useKnown<Member[]>(project.id ? `/v1/workspace/projects/${encodeURIComponent(project.id)}/members` : null, { read: () => workspaceApi.members(project.id) });
  const names = (value ?? []).filter((m) => (m.role === "admin" || m.role === "owner") && !m.inactive).map((m) => m.handle);
  return (
    <>
      {names.length > 0 && <>Ask {lists.format(names.length > 4 ? [...names.slice(0, 3), "another admin"] : names)}. </>}
      {role && (
        <button type="button" className={className} onClick={(e) => role(e.currentTarget)}>
          Ask for a role
        </button>
      )}
    </>
  );
}
