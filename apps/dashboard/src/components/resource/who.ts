import type { Person } from "@/components/workspace/team/people";
import type { Reach } from "@/lib/access-api";
import type { Role } from "@/lib/workspace-api";

export type May = { user: string; handle: string; role: string; /** The group or the organisation that gives it. */ through?: string; asks?: boolean };
type Asked = {
  people?: readonly Person[];
  /** rolld's answer: everybody for an admin, and only oneself for anybody else. */
  reach?: Reach;
  project: string;
  /** A role that's enough wherever it's held. */
  sure: (role: Role) => boolean;
};
/**
 * Who of a project's people may do something, and who can't. Somebody is only said not to where rolld
 * named everybody who can; where it didn't, `hidden` says there may be more.
 */
export function whoOf({ people = [], reach, project, sure }: Asked): { may: May[]; not: string[]; hidden: boolean } {
  const lines = new Map((reach?.lines ?? []).filter((l) => l.user && (l.kind === "person" || l.kind === "admin")).map((l) => [l.user!, l]));
  const told = !!reach && reach.seen !== "own" && !reach.people;
  const here = people.filter((p) => !p.inactive);
  const may: May[] = [];
  const rest: string[] = [];
  for (const p of here) {
    const line = lines.get(p.user);
    // roll's own people always can, and a project's admin isn't told who they are: their role says it.
    if (!line && (reach?.never || !sure(p.ways[0].role))) {
      rest.push(p.handle);
      continue;
    }
    const given = line?.role && "role" in line.role ? line.role.role : undefined;
    const way = p.ways.find((w) => w.role === given) ?? p.ways[0];
    may.push({ user: p.user, handle: p.handle, role: way.role, through: way.name, asks: line?.outcome === "ask" });
  }
  // In a group nobody here can look into, or, for roll's own people, in another project it's in.
  for (const [user, l] of lines) {
    if (l.kind !== "person" || people.some((p) => p.user === user)) continue;
    const role = l.role && "role" in l.role ? l.role : undefined;
    may.push({ user, handle: l.handle ?? user, role: role?.role ?? "owner", through: role && role.project !== project ? "another project" : undefined, asks: l.outcome === "ask" });
  }
  const whole = told && !reach!.next;
  return { may, not: whole ? rest : [], hidden: !whole && rest.length > 0 };
}
