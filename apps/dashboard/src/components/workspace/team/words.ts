import type { InvitedRepo, PlacedResource, ResourceKind, Role, RoleRules } from "@/lib/workspace-api";
import type { Person, Way } from "./people";

/** What a role is, by what somebody notices. Only what rolld holds to today (docs/members.md, "What changes for each product"). */
export const roleSays: Record<Role, string> = {
  viewer: "Looks, changes nothing",
  developer: "Builds. Can't change Production",
  admin: "Production too, and can invite people",
  owner: "An admin who can delete the project",
};
/** What a developer reaches where nothing is named, as this rolld is set up. */
export type Usual = RoleRules["developer_default"];
export const saysOf = (role: Role, usual: Usual) => (role === "developer" && usual !== "unprotected" ? (usual === "all" ? "Builds in every environment" : "Builds where you say") : roleSays[role]);
export const roleName = (r: Role) => r[0].toUpperCase() + r.slice(1);

export const list = (names: string[]) => (names.length > 3 ? `${names.slice(0, 2).join(", ")} and ${names.length - 2} more` : names.length > 1 ? `${names.slice(0, -1).join(", ")} and ${names.at(-1)}` : names[0]);
export const whose = (name: string) => `${name}'${name.endsWith("s") ? "" : "s"}`;
type Card = Pick<PlacedResource, "kind" | "ref" | "provisioning"> & { name: string; /** Whether the project's people reach it by their role, as the server says (`GET …/can`). */ members?: boolean };

/**
 * Whether a developer opens what's in one that has no environments: its own mark decides (`mark`), or they do or don't
 * whatever it says. The same as roll-auth's `roles::rules`, where a cluster is only open to whoever is let in nowhere by name.
 */
function opens(kind: ResourceKind, named: boolean, usual: Usual): "mark" | "yes" | "no" | undefined {
  if (kind === "redis" || kind === "sqlite" || kind === "mysql" || kind === "tasks") return usual === "none" ? "no" : "mark";
  if (kind === "search") return named || usual === "none" ? "no" : usual === "all" ? "yes" : "mark";
  return kind === "postgres" ? "no" : undefined;
}
/** What a role doesn't settle for the cards of this project. `marked`: open to them while it isn't protected. */
export function exceptions<C extends Card>({ role, environments }: Pick<Way, "role" | "environments">, cards: readonly C[], usual: Usual): { says: string[]; marked: C[] } {
  // Only the server's own no counts: a wrong "can't open" would be believed. One still being made has no home yet.
  const shut = (c: C) => c.members === false && !c.provisioning;
  const says: string[] = [];
  const reached = cards.filter((c) => !shut(c));
  const how = (c: C) => (role === "developer" ? opens(c.kind, !!environments, usual) : undefined);
  const looks = reached.filter((c) => how(c) === "no");
  if (looks.length) says.push(`${list(looks.map((c) => c.name))}: they can look, not change`);
  const no = cards.filter(shut).map((c) => c.name);
  if (no.length) says.push(`${list(no)}: people you invite can't open ${no.length > 1 ? "these" : "it"} yet`);
  const code = cards.filter((c) => c.kind === "repo").map((c) => c.name);
  if (code.length) says.push(`${list(code)}: a role here doesn't open the code. Let them in on its page`);
  return { says, marked: reached.filter((c) => how(c) === "mark") };
}

/** What a role lets somebody do, where it's narrowed too. `called`: an environment's name. */
export const inShort = (w: Pick<Way, "role" | "environments">, usual: Usual, called: (slug: string) => string) => (w.role === "developer" && w.environments?.length ? `Builds in ${list(w.environments.map(called))}` : saysOf(w.role, usual));
/** A repository without its owner. */
export const repoName = (name: string) => name.slice(name.indexOf("/") + 1);
/** What an invite's code lets somebody do ("push to my-shop"), and what a landing then does to Production. */
function codeOf(repos: readonly InvitedRepo[]): { may: string[]; lands: string } {
  const named = repos.flatMap((r) => (r.name ? [{ ...r, name: repoName(r.name) }] : []));
  const [push, read] = (["write", "read"] as const).map((p) => named.filter((r) => r.permission === p));
  const straight = push.filter((r) => r.production?.state === "straight");
  const may = [...(push.length ? [`push to ${list(push.map((r) => r.name))}`] : []), ...(read.length ? [`read the code of ${list(read.map((r) => r.name))}`] : [])];
  const where = push.length === 1 ? `on ${list(straight[0]?.production?.branches ?? [])}` : `in ${list(straight.map((r) => r.name))}`;
  // Not known isn't a no: nobody is told they can't change Production where they might.
  return { may, lands: straight.length ? `What lands ${where} goes to Production.` : push.some((r) => !r.production || r.production.state === "unknown") ? "What lands there may go to Production." : "" };
}
/** The same said to whoever is invited, in a sentence. `repos`: the code that comes with it. */
export function youMay(w: Pick<Way, "role" | "environments">, usual: Usual, called: (slug: string) => string, repos: readonly InvitedRepo[] = []): string {
  if (w.role === "viewer") return "You can look around, and change nothing.";
  const { may, lands } = codeOf(repos);
  const also = may.length ? ` You can also ${list(may)}.${lands && ` ${lands}`}` : "";
  if (w.role === "admin") return `You can change everything here, Production too, and invite people.${also}`;
  if (w.role === "owner") return `You can do everything here, and delete the project.${also}`;
  if (w.environments?.length) return `You can build in ${list(w.environments.map(called))}.${also}`;
  if (may.length && usual === "unprotected") return `You can ${list(["build here", ...may])}${lands ? `. ${lands}` : ", but not change Production."}`;
  if (may.length) return `${youMay(w, usual, called)}${also}`;
  return usual === "unprotected" ? "You can build here, but not change Production." : usual === "all" ? "You can build in every environment." : "You can build where an admin lets you.";
}
export const through = (w: Way) => (w.from === "group" ? `Through the group ${w.name}` : w.from === "org" ? `Through ${w.name}` : "");
/** Why somebody can't take themselves out here, and what they can do instead. */
export const staysIn = ({ direct, ways: [top] }: Pick<Person, "direct" | "ways">, project: string) =>
  direct
    ? `You're the only owner, so you can't leave. Make somebody else an owner first, or delete ${project} in its settings.`
    : top.from === "org"
      ? `You're in through ${top.name}, so you can only leave ${project} by leaving ${top.name}.`
      : `You're in through the group ${top.name}, so you can't leave here. Whoever looks after the group can take you out of it.`;
