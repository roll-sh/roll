import { useState } from "react";
import { useSession } from "@/lib/accounts-session";
import { codeApi } from "@/lib/code-api";
import { showNotice } from "@/lib/notice";
import { setScope, useOrgs, type Scope } from "@/lib/org-scope";
import { managesOrg, orgsApi, type Org } from "@/lib/orgs-api";
import { needsReauth, toDo } from "@/lib/reauth";
import { ApiError } from "@/lib/roll-api";
import { isViewerAdmin, useViewer } from "@/lib/viewer";
import { workspaceApi, type WorkspaceProject } from "@/lib/workspace-api";
import { loadWorkspace } from "@/lib/workspace-store";
import { Pick, Setting } from "../../resource/settings";
import { refusalOf } from "../../resource/service/words";
import { useProjectPeople } from "../team/people";
import { Asks } from "./parts";
import { few } from "./words";

const called = (o: { name: string; display_name?: string }) => o.display_name || o.name;
const A_ROLE: Record<Org["base_project_role"], string> = { none: "", viewer: "a viewer", developer: "a developer", admin: "an admin" };

/**
 * Whose it is. A person's own goes into an organisation they run, and an organisation's out of it to
 * whoever runs that; its people and its canvas stay either way. Only its owner lets it go: that person,
 * the organisation's owners and admins, or roll's admins for one of roll's own. Everybody else reads whose it is.
 */
export function Owner({ project, may }: { project: WorkspaceProject; may: boolean }) {
  const { orgs } = useOrgs();
  const session = useSession();
  const admin = isViewerAdmin(useViewer());
  const { people, error } = useProjectPeople(project);
  const me = session.status === "signed_in" ? session.user : undefined;
  // Closed again, the button it came from has the keyboard.
  const [open, setOpen] = useState<boolean>();
  const [to, choose] = useState<string>();
  const inOrg = project.owner?.startsWith("org_");
  const from = orgs.find((o) => o.id === project.owner);
  const org = from ?? project.org;
  const mine = !!project.owner && project.owner === me?.id;
  // Nobody has to be told whose it is while there's only them.
  if (inOrg ? !org : !orgs.length && (project.owner ? mine : admin)) return null;
  const into = inOrg ? [] : orgs.filter((o) => managesOrg(o.role));
  const target = into.find((o) => o.id === to) ?? into[0];
  const out = inOrg && from && managesOrg(from.role) && me;
  // roll's admins have no role in any organisation, and `managesOrg` counts them.
  const leaves = inOrg ? !!from && managesOrg(from.role) : project.owner ? mine : admin;
  const goes = may && leaves && (out || target);
  /** Somebody else changed who may since the page was read. */
  const refused = (e: unknown): never => {
    if (!(e instanceof ApiError) || e.status !== 403 || needsReauth(e)) throw e;
    if (target && e.message.includes("into an org")) throw new Error(`Only ${called(target)}'s owners and admins can move a project into it.`);
    throw new Error(inOrg ? `Only ${org ? called(org) : "the organisation"}'s owners and admins can move this project.` : project.owner ? "Only whoever owns this project can move it." : "Only an admin of roll can move this project.");
  };
  const theirs = () => (people ? `${people.find((p) => p.user === project.owner)?.handle ?? `Somebody who isn't in ${project.name}`} owns it and pays for it.` : error ? "Whose it is couldn't be read." : undefined);
  const owner = org ? `${called(org)} owns it and pays for it.` : !project.owner ? "It belongs to roll's admins." : mine ? "You own it and pay for it." : session.status === "loading" ? undefined : theirs();
  return (
    <Setting
      name="Owner"
      hint={owner}
      control={
        goes && !open ? (
          <button type="button" className="ls-button" autoFocus={open === false} onClick={() => setOpen(true)}>
            {out ? "Make it yours…" : into.length > 1 ? "Move it to an organisation…" : `Move it to ${called(target!)}…`}
          </button>
        ) : (
          goes && open && into.length > 1 && <Pick label="Which organisation" value={target!.id} options={into.map((o) => [o.id, called(o)] as const)} onChange={choose} />
        )
      }
    >
      {goes &&
        open &&
        (out ? (
          <Move
            project={project}
            close={() => setOpen(false)}
            verb="Make it yours"
            who={`Its people stay. Whoever is only in it through ${called(from)} can't open it any more, and what they signed in with for it stops working.`}
            pays={`You, not ${called(from)}, from then on.`}
            run={() => orgsApi.takeProject(project.id).catch(refused)}
            scope="personal"
            repos={{ from: from.name, into: me!.handle }}
            done={`${project.name} is yours now`}
          />
        ) : (
          <Move
            key={target!.id}
            project={project}
            close={() => setOpen(false)}
            verb={`Move it to ${called(target!)}`}
            who={target!.base_project_role === "none" ? `Its people stay. Nobody else in ${called(target!)} gets in by that, except its admins.` : `Its people stay, and everybody in ${called(target!)} gets in as ${A_ROLE[target!.base_project_role]}.`}
            pays={`${called(target!)}, from then on.`}
            run={() => orgsApi.transferProject(project.id, target!.id).catch(refused)}
            scope={target!.id as Scope}
            repos={{ from: me?.handle ?? "", into: target!.name }}
            done={`${project.name} is in ${called(target!)} now`}
          />
        ))}
    </Setting>
  );
}

type MoveProps = { project: WorkspaceProject; close: () => void; verb: string; who: string; pays: string; run: () => Promise<unknown>; scope: Scope; repos: { from: string; into: string }; done: string };
function Move({ project, close, verb, who, pays, run, scope, repos, done }: MoveProps) {
  // Its repositories on roll go along, unless somebody says no.
  const its = project.resources.filter((r) => r.kind === "repo" && r.ref.split("/")[0] === repos.from);
  const [along, take] = useState(true);
  return (
    <Asks
      label={verb}
      verb={verb}
      close={close}
      rows={[
        ["Who can open it", who],
        ["Who pays", pays],
        [
          its.length === 1 ? "Its repository" : "Its repositories",
          its.length > 0 && (
            <label className="ps-check">
              <input type="checkbox" checked={along} onChange={(e) => take(e.target.checked)} />
              <span>
                {few(its.map((r) => r.ref))} {its.length === 1 ? "moves" : "move"} to {repos.into} too. The old {its.length === 1 ? "address goes" : "addresses go"} on working.
              </span>
            </label>
          ),
        ],
      ]}
      run={async () => {
        await toDo(verb, run);
        const stuck: string[] = [];
        // Each under its new name, on the spot where it was.
        for (const r of along ? its : []) {
          let moved: string | undefined;
          try {
            moved = (await codeApi.transferRepo(r.ref, repos.into)).full_name;
            if (moved === r.ref) continue;
            await workspaceApi.place(project.id, "repo", moved, r.x, r.y);
            await workspaceApi.unplace(project.id, "repo", r.ref);
          } catch (e) {
            // Its card has the old address then, which goes on working.
            stuck.push(moved ? `${r.ref} is ${moved} now, but its card isn't: ${refusalOf(e)}` : `${r.ref} stayed where it was: ${refusalOf(e)}`);
          }
        }
        await loadWorkspace();
        setScope(scope);
        showNotice(stuck.length ? { text: `${done}. ${stuck.join(" ")}`, error: true } : { text: done });
        close();
      }}
    />
  );
}
