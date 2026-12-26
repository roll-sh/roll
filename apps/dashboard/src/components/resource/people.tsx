import { useKnown } from "@/lib/known";
import { TEAM_MAIL } from "@/lib/team-mail";
import { workspaceApi, type Member, type WorkspaceProject } from "@/lib/workspace-api";
import { openTeam } from "../workspace/team/open";
import { useOpenCard } from "./open";
import type { Environment } from "./page";

const lists = new Intl.ListFormat("en-US", { type: "disjunction" });
/** What only roll's own admins may for now, whatever somebody's role in the project is, and how to reach them. */
export const OnlyRoll = ({ children = "can" }: { /** "can make one" */ children?: string }) => (
  <>
    For now only roll&apos;s own team {children}. Write to{" "}
    <a href={`mailto:${TEAM_MAIL}`} className="text-accent hover:underline">
      {TEAM_MAIL}
    </a>{" "}
    if you need it.
  </>
);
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
