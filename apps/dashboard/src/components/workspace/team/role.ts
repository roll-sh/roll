import { useEffect, useMemo, useRef } from "react";
import type { Elevation, ElevationAsk, ElevationRole } from "@/lib/access-api";
import { useSession } from "@/lib/accounts-session";
import { PRODUCTION } from "@/lib/apps-services";
import { useKnown } from "@/lib/known";
import { showNotice } from "@/lib/notice";
import { ApiError, callQuiet } from "@/lib/roll-api";
import { ROLES, type ElevationPolicy, type GroupRole, type ResourceKind, type Role, type WorkspaceProject } from "@/lib/workspace-api";
import { stamp } from "../../resource/service/words";
import { openTeam, type Open } from "./open";
import type { Person } from "./people";
import { whenOf } from "./when";
import { list, roleName } from "./words";

/** One thing on one card, asked for in place of a role: `role` is `null` then. */
type OneThing = { product: string; resource: string; environment: string | null; action: string };
/** One who asked for a role, or for one thing, for a while, as rolld says it. */
export type Ask = Elevation & { thing?: OneThing | null };
export type Length = ElevationAsk["for"];
export const LONG: Record<Length, string> = { "15m": "15 minutes", "1h": "1 hour", "4h": "4 hours", "8h": "8 hours", "1d": "a day" };

export const policyPath = (project: string) => `/v1/workspace/projects/${encodeURIComponent(project)}/elevation-policy`;
export const asksPath = (project: string) => `/v1/access/elevations?project=${encodeURIComponent(project)}`;
export const askPath = (id: string) => `/v1/access/elevations/${encodeURIComponent(id)}`;

/** Who looks, as rolld names who asked and who answered. Its own admins are people here too. */
export function useMyId() {
  const session = useSession();
  return session.status === "signed_in" ? session.user.id : undefined;
}

export const usePolicy = (project: string) => useKnown<ElevationPolicy>(policyPath(project), { read: () => callQuiet(policyPath(project)) });

/** It's still waiting, or somebody has the role now. */
export const going = (a: Pick<Ask, "state" | "until">, now = Date.now()) => a.state === "unconfirmed" || a.state === "pending" || lent(a, now);
export const lent = (a: Pick<Ask, "state" | "until">, now = Date.now()) => a.state === "active" && (a.until ?? 0) > now;

/**
 * Everything this person asked for here, and what waits for their answer. rolld doesn't list what others have by now, except to its own admins:
 * whoever knows the one can open it.
 */
export function useAsks(project: string) {
  const all = useKnown<Ask[]>(asksPath(project), { every: 30_000, read: () => callQuiet(asksPath(project)) });
  return useMemo(() => ({ all: all.value, now: (all.value ?? []).filter((a) => going(a)), error: all.value ? undefined : all.error, again: all.again }), [all]);
}

/** What waits for this person's answer: never their own, nor one they said yes to. */
export function useAsksForMe(project: string): Ask[] {
  const me = useMyId();
  return useAsks(project).now.filter((a) => a.state === "pending" && a.user !== me && !a.approved_by.includes(me ?? ""));
}

const where = (env: string | null | undefined, called: (slug: string) => string) => (env ? called(env) : "every environment");
/** "an admin in Production". */
export const roleIn = (a: { role: ElevationRole; environment?: string | null }, called: (slug: string) => string) => `${a.role === "admin" ? "an admin" : "a developer"} in ${where(a.environment, called)}`;
const DOES: Record<string, string> = { deploy: "Deploys", write: "Changes", reveal: "Reads" };
const ONE: Record<string, string> = { apps: "one app", redis: "one database", sqlite: "one database", mysql: "one database", search: "one cluster", tasks: "one task server" };
/** "Deploys one app in Production". rolld says which one only by its id. */
const thingSaid = (t: OneThing, called: (slug: string) => string) => `${DOES[t.action] ?? "Manages"} ${ONE[t.product] ?? "one thing"}${t.environment ? ` in ${called(t.environment)}` : ""}`;
/** "Admin in Production until 15:05", in somebody's row. */
export const lentSaid = (a: Pick<Ask, "role" | "thing" | "environment" | "until">, called: (slug: string) => string) => `${a.thing ? thingSaid(a.thing, called) : `${roleName(a.role)} in ${where(a.environment, called)}`} until ${whenOf(a.until!)}`;

/** A role somebody has for a while because of one person's yes: whose, what it is, and what ends it. */
export type SaidYes = { id: string; name: string; says: string; end: string };
/** What `user` said yes to that still runs. It goes on when they're out, so taking them out asks about it (docs/permissions.md). */
export const yesesOf = (asks: readonly Ask[], user: string, said: (user: string) => string, called: (slug: string) => string): SaidYes[] =>
  asks
    .filter((a) => lent(a) && a.user !== user && a.approved_by.includes(user))
    .map((a) => {
      const others = a.approved_by.filter((u) => u !== user).map(said);
      return { id: a.id, name: a.handle, says: [lentSaid(a, called), others.length > 0 && `${list(others)} said yes too`].filter(Boolean).join(", "), end: askPath(a.id) };
    });

/** What the role gives for that while (roll-auth's `elevation_rules`). An environment's never reaches what has none. `apps`: whether they run here. */
export function gives(role: ElevationRole, env: string | undefined, called: (slug: string) => string, apps: boolean): string {
  if (!apps) return role === "admin" ? (env ? "Reads, changes and deletes values and settings there" : "Everything an admin does with databases and values") : `Reads and changes values and settings${env ? " there" : ""}`;
  if (role === "admin") return env ? `Puts apps live there, reads and changes values and settings` : "Everything an admin does with apps, databases and values";
  if (!env) return "Reads and changes values and settings, puts nothing live in Production";
  return env === PRODUCTION ? "Reads and changes values and settings, puts nothing live" : `Deploys to ${called(env)}, reads and changes values and settings`;
}
const and = new Intl.ListFormat("en-GB");
type Card = { kind: ResourceKind; name: string };
/** Never for somebody who isn't one of rolld's own admins, whatever their role (docs/members.md). */
const closed: ResourceKind[] = ["bucket", "stream", "queue", "nosql", "tasks", "repo"];
/** What stays as it is for them. */
export function without(role: ElevationRole, env: string | undefined, cards: readonly Card[]): string {
  const same = cards.filter((c) => c.kind !== "ci" && (env ? c.kind !== "service" : closed.includes(c.kind) || (role === "developer" && c.kind === "postgres"))).map((c) => c.name);
  return and.format(["Who is in the project", "saying yes for others", ...(same.length > 3 ? [...same.slice(0, 2), `${same.length - 2} more cards`] : same)]);
}

/** How many have to say yes. Where it isn't known to be unprotected, rolld takes the stricter number. */
export const needs = (policy: ElevationPolicy, env: string | undefined, envs: readonly { slug: string; protected: boolean }[] | undefined) => (env && envs?.find((e) => e.slug === env)?.protected === false ? policy.approvals : policy.protected_approvals);

/** Who may say yes: the ones that can be named, and whether there are others. */
export function answerers(approvers: readonly string[], people: readonly Person[], groups: readonly GroupRole[] | undefined, asker?: string): { people: Person[]; others: string[] } {
  const has = (p: Person, x: string) => {
    if (x === "role:owner" || x === "role:admin") return p.ways[0].role === "owner" || (x === "role:admin" && p.ways[0].role === "admin");
    const group = x.startsWith("group:") && groups?.find((g) => g.group === x.slice(6));
    return group ? p.ways.some((w) => w.from === "group" && w.name === group.name) : p.user === x;
  };
  const can = people.filter((p) => p.user !== asker && !p.inactive && approvers.some((x) => has(p, x)));
  const others = approvers.filter((x) => !x.startsWith("role:") && x !== asker && !people.some((p) => has(p, x))).map((x) => (x.startsWith("group:") ? `the group ${groups?.find((g) => g.group === x.slice(6))?.name ?? "of others"}` : "somebody outside the project"));
  return { people: can, others: [...new Set(others)] };
}

/** How it ended, in a sentence. `said`: somebody's name, "You" for who looks. */
export function endOf(a: Ask, said: (user: string) => string): string {
  const by = (user: string | null) => (user && user !== "roll" ? said(user) : undefined);
  if (a.state === "denied") {
    if (a.decided_by === a.user) return `${said(a.user)} took it back`;
    return by(a.decided_by) ? `${by(a.decided_by)} said no` : `${said(a.user)} left the project`;
  }
  if (a.state === "ended") {
    const at = a.ended_at ? `, ${stamp(a.ended_at)}` : "";
    if (a.ended_by === a.user) return `${said(a.user)} gave it back${at}`;
    return by(a.ended_by) ? `${by(a.ended_by)} ended it${at}` : `It ended as ${said(a.user)} left the project${at}`;
  }
  return a.until ? `Over since ${stamp(a.until)}` : "Nobody answered in time";
}
/** Why somebody said no, unless it's only rolld's own word for taking it back. */
export const whyNot = (a: Pick<Ask, "denied_why" | "ended_why">) => [a.denied_why, a.ended_why].find((w) => w && w !== "withdrawn");

/** What went wrong with an answer or an ask, as somebody would say it. */
export function wrongWith(e: unknown): string {
  if (!(e instanceof ApiError)) return e instanceof Error && e.message.startsWith("Not confirmed") ? "You didn't confirm it's you, so nothing changed." : "That didn't work. Try again.";
  if (e.code === "limit") return "You have five of these already. Take one back first.";
  if (e.code === "elevation_off") return "This was turned off meanwhile. Ask an admin.";
  if (e.code === "not_approver" || e.code === "forbidden") return "You can't answer this one any more.";
  if (e.status === 409) return "This changed meanwhile. Look again.";
  if (e.status === 404) return "This isn't there any more.";
  return e.status === 400 ? "An admin changed what can be asked for. Look again." : "That didn't work. Try again.";
}

/** `roll access request`, `roll projects members invite --push` and rolld's own links lead to the old address, with what to ask for in it. */
export function linked(search: string): Open | null {
  const q = new URLSearchParams(search);
  const confirm = q.get("confirm");
  if (confirm && /^apr_\w+$/.test(confirm)) return { what: "ask", id: confirm };
  const [invite, role] = [q.get("invite"), q.get("role") as Role | null];
  if (invite && /^\S+@\S+\.\S+$/.test(invite)) {
    const several = (name: string) => (q.get(name) ?? "").split(",").filter(Boolean);
    const environments = several("env");
    return { what: "people", invite, ...(role && ROLES.includes(role) && { draft: { role, environments: role === "developer" && environments.length ? environments : null, push: several("push") } }) };
  }
  return q.has("elevate") ? { what: "role", link: search } : null;
}

/** The same wish again, to ask it once more. */
export const again = (a: Pick<Ask, "role" | "environment" | "for" | "reason">) => `?${new URLSearchParams({ elevate: a.role, env: a.environment ?? "", for: a.for, reason: a.reason })}`;

/** Says it wherever this person is in the project once somebody answers what they asked. */
export function useAnswered(project: WorkspaceProject, said: (user: string) => string, called: (slug: string) => string) {
  const { all } = useAsks(project.id);
  const me = useMyId();
  const was = useRef<Map<string, Ask["state"]>>(undefined);
  useEffect(() => {
    if (!all) return;
    for (const a of all) {
      if (a.user !== me || was.current?.get(a.id) !== "pending" || a.state === "pending") continue;
      const see = { label: "See", run: () => openTeam({ what: "ask", id: a.id }) };
      if (lent(a)) showNotice({ text: `${list(a.approved_by.map(said))} said yes. You're ${roleIn(a, called)} until ${whenOf(a.until!)}`, action: see });
      else if (a.state === "denied" && a.decided_by !== me) showNotice({ text: endOf(a, said), action: see });
    }
    was.current = new Map(all.map((a) => [a.id, a.state]));
  }, [all, me]);
}
