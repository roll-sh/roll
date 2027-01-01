import { useEffect, useMemo } from "react";
import { subscribeToken } from "@/lib/code-token";
import { useKnown } from "@/lib/known";
import type { Org, OrgMember } from "@/lib/orgs-api";
import { ApiError, call } from "@/lib/roll-api";
import { ROLES, type GroupRole, type Member, type Role, type WorkspaceProject } from "@/lib/workspace-api";

/** One way somebody is in a project. A role a group or an organisation gives (its own, or one it's shared with) is changed there, not here. */
export type Way = { from: "direct" | "group" | "org"; /** The group's or the organisation's name. */ name?: string; /** The group, or the organisation it's shared with as one. */ group?: string; role: Role; environments: string[] | null };
export type Person = {
  user: string;
  handle: string;
  /** Only for the project's admins. */
  email?: string;
  inactive?: boolean;
  /** The strongest first. Roles add up, so this is what they may do. */
  ways: readonly [Way, ...Way[]];
  /** Added one by one, which is the only way to change here. */
  direct?: Member;
};
type InGroup = { user: string; handle: string; email?: string };
export type Sources = {
  members: Member[];
  groups: { group: GroupRole; people: InGroup[] }[];
  org?: { name: string; base: Org["base_project_role"]; people: OrgMember[] };
};

const rank = (r: Role) => ROLES.indexOf(r);

/** The organisation a project is shared with, where a group's role is that (docs/orgs.md, "Sharing a project"). */
export const orgOf = (g: Pick<GroupRole, "source">): string | undefined => (g.source?.startsWith("org:") ? g.source.slice(4) : undefined);
/** A group as a sentence has it; an organisation goes by its name. */
export const groupCalled = (g: Pick<GroupRole, "source" | "name">) => (orgOf(g) ? g.name : `the group ${g.name}`);

/** Everybody who's in a project, however they got in, as rolld adds their roles up (docs/members.md, docs/orgs.md). */
export function peopleOf({ members, groups, org }: Sources): Person[] {
  const all = new Map<string, Omit<Person, "ways"> & { ways: Way[] }>();
  const add = (who: InGroup & { inactive?: boolean }, way: Way) => {
    const was = all.get(who.user);
    if (!was) return void all.set(who.user, { user: who.user, handle: who.handle, email: who.email, inactive: who.inactive, ways: [way] });
    was.ways.push(way);
    was.email ??= who.email;
    was.inactive ||= who.inactive;
  };
  for (const m of members) {
    add(m, { from: "direct", role: m.role, environments: m.environments });
    all.get(m.user)!.direct = m;
  }
  for (const { group, people } of groups) for (const p of people) add(p, { from: orgOf(group) ? "org" : "group", name: group.name, group: group.group, role: group.role, environments: group.environments });
  for (const p of org?.people ?? []) {
    const role = p.role === "member" ? org!.base : p.role;
    if (role !== "none") add(p, { from: "org", name: org!.name, role, environments: null });
  }
  return [...all.values()]
    .map((p) => ({ ...p, ways: p.ways.sort((a, b) => rank(b.role) - rank(a.role)) as [Way, ...Way[]] }))
    .sort((a, b) => rank(b.ways[0].role) - rank(a.ways[0].role) || a.handle.localeCompare(b.handle));
}

/** Who is out when `group` goes, and who is in another way too. */
export function goesWith(group: string, people: readonly Person[]) {
  const through = people.filter((p) => p.ways.some((w) => w.group === group));
  const goes = (p: Person) => p.ways.every((w) => w.group === group);
  return { out: through.filter(goes), stay: through.filter((p) => !goes(p)) };
}

export const membersPath = (project: string) => `/v1/workspace/projects/${encodeURIComponent(project)}/members`;
export const groupsPath = (project: string) => `/v1/workspace/projects/${encodeURIComponent(project)}/groups`;
export const invitesPath = (project: string) => `/v1/workspace/projects/${encodeURIComponent(project)}/invites`;
/** What a group answers at most in one page. */
const PAGE = 500;

/** What everybody seen in a project was called: whoever left it, or deleted it, is in no list any more. */
const met = new Map<string, string>();
export const metAs = (user: string) => met.get(user);
// Somebody else may look now.
if (typeof window !== "undefined") subscribeToken(() => met.clear());

/**
 * The one list of a project's people, for every page that names somebody: who's in, mentions, handing
 * something over, "Who can use it". Logins (a Postgres role, a Redis user) are not people and not in it.
 */
export function useProjectPeople(project: WorkspaceProject) {
  const { id } = project;
  const members = useKnown<Member[]>(id ? membersPath(id) : null);
  const groups = useKnown<GroupRole[]>(id ? groupsPath(id) : null);
  const ids = groups.value?.map((g) => g.group).join();
  const inGroups = useKnown<(InGroup[] | null)[]>(ids ? `${groupsPath(project.id)}?people=${ids}` : null, {
    read: () =>
      Promise.all(
        ids!.split(",").map((g) =>
          call<InGroup[]>("GET", `/v1/workspace/groups/${encodeURIComponent(g)}/members?limit=${PAGE}`).catch((e) => {
            // Somebody who isn't in it doesn't see who is.
            if (e instanceof ApiError && [403, 404].includes(e.status)) return null;
            throw e;
          }),
        ),
      ),
  });
  const at = project.org ? `/v1/orgs/${encodeURIComponent(project.org.id)}` : null;
  const org = useKnown<Org>(at);
  const inOrg = useKnown<OrgMember[]>(at && `${at}/members`);

  const all = useMemo(() => {
    const heard = groups.value?.map((group, i) => ({ group, people: inGroups.value?.[i] })) ?? [];
    // Nobody is in no project.
    const people = !project.id ? [] : members.value && peopleOf({ members: members.value, groups: heard.map((g) => ({ ...g, people: g.people ?? [] })), org: org.value && inOrg.value && project.org && { name: project.org.display_name || project.org.name, base: org.value.base_project_role, people: inOrg.value } });
    /** Where somebody could be in through that this person can't look into. While it's still being asked, nothing is said. */
    const unseen = [
      ...(groups.error && !groups.value ? ["its groups"] : []),
      ...heard.filter((g) => (inGroups.value ? !g.people || g.people.length >= PAGE : inGroups.error)).map((g) => groupCalled(g.group)),
      ...(project.org && ((org.error && !org.value) || (inOrg.error && !inOrg.value)) ? [project.org.display_name || project.org.name] : []),
    ];
    return {
      people,
      groups: groups.value,
      unseen,
      error: members.value ? undefined : members.error,
      again: () => Promise.all([members, groups, inGroups, org, inOrg].map((k) => k.again())).then(() => {}),
    };
  }, [project, members, groups, inGroups, org, inOrg]);
  useEffect(() => void all.people?.forEach((p) => met.set(p.user, p.handle)), [all.people]);
  return all;
}
