import { UserRoundPlus } from "lucide-react";
import { useSession } from "@/lib/accounts-session";
import { useRoster } from "@/lib/bots-roster";
import { scopeOfName, scopesOfProject, useDesk, useDesks } from "@/lib/desks";
import { useOrgs, type Scope } from "@/lib/org-scope";
import { managesOrg } from "@/lib/orgs-api";
import { useProjectList } from "@/lib/project-list";
import { openOrg } from "../orgs/org-sheet-open";
import { Portrait } from "../repo/avatar";

/** Whose a project is where the desk doesn't say: one that's shared with the desk's own org needs no saying. */
const brought = (scopes: Scope[], all: Scope[]) => (scopes.some((s) => all.includes(s)) ? [] : scopes.slice(0, 1));

/**
 * Whose Home this is, over what it says: the person's own or an organisation's, with who else is in
 * it, a press away from its people. A desk of several says each. Its height is there before the
 * orgs are read, so nothing under it moves.
 */
export function HomeWhose() {
  const desk = useDesk();
  const { desks } = useDesks();
  const session = useSession();
  const orgs = useOrgs();
  const bots = useRoster().bots;
  const { projects } = useProjectList();
  const me = session.status === "signed_in" ? session.user.handle : null;
  const on = new Set<Scope>([...desk.all, ...projects.flatMap((p) => brought(scopesOfProject(p.project, orgs), desk.all)), ...bots.map((b) => scopeOfName(b.bot.owner, orgs.orgs))]);
  const its = orgs.orgs.filter((o) => on.has(o.id as Scope));
  // Somebody in no organisation has only their own: before they're read, the desks know.
  const alone = orgs.status === "ready" ? !orgs.orgs.length : !desks.some((d) => d.all.some((s) => s !== "personal"));
  if (alone || session.status === "anonymous") return null;
  return (
    <ul aria-label="Whose this is" className="flex min-h-7 flex-wrap items-center gap-x-4 gap-y-1 text-[13px]">
      {me && orgs.status !== "loading" && on.has("personal") && (
        <li className="flex h-7 items-center gap-2">
          <Portrait name={me} size={18} />
          <span className="font-medium">{me}</span>
          <span className="text-subtle">{its.length ? "you" : "your own things"}</span>
        </li>
      )}
      {its.map((o) => {
        const only = o.members <= 1;
        return (
          <li key={o.id}>
            <button type="button" onClick={() => openOrg(o.id)} title={managesOrg(o.role) ? "Invite and manage people" : "See its people"} className="group flex h-7 items-center gap-2 rounded-md outline-none focus-visible:ring-2 focus-visible:ring-accent/60">
              <Portrait name={o.name} size={18} org />
              <span className="font-medium">{o.display_name || o.name}</span>
              <span className="text-subtle transition-colors duration-150 group-hover:text-fg">{only ? "only you so far" : `${o.members} people`}</span>
              {only && managesOrg(o.role) && (
                <span className="flex items-center gap-1.5 text-accent">
                  <UserRoundPlus className="size-3.5" />
                  Invite people
                </span>
              )}
            </button>
          </li>
        );
      })}
    </ul>
  );
}
