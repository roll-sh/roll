import type { Service } from "@/lib/apps-api";
import { toDo } from "@/lib/reauth";
import { ApiError, callQuiet } from "@/lib/roll-api";
import { canDo, workspaceApi, type MoveAsks, type PlacedResource, type ProjectCan, type ResourceKind, type RoleRules, type SharedFrom, type WorkspaceProject } from "@/lib/workspace-api";
import { manages } from "@/lib/workspace-members";
import { freeSpot, KIND_PRODUCT, resourceKey, spotWithin, type ResourceView } from "@/lib/workspace-resources";
import { workspace, workspaceState } from "@/lib/workspace-store";
import { everyFolder } from "@/lib/secrets-folders";
import { appOf, stopsSaid, whatStops } from "@/lib/secrets-moves";
import { confirmAction, type Said } from "../confirm-dialog";
import { cardHref } from "../resource/address";
import { envName, refusalOf } from "../resource/service/words";
import { settingsHref } from "./settings/open";
import { few, fewOf } from "./settings/words";

/**
 * Kinds that are at home in a project: its people are the ones who get in. An app is too, but more than that
 * changes when it goes, so it moves in its own settings. The rest go by a name and only their card moves.
 */
const HOMED: ReadonlySet<ResourceKind> = new Set(["postgres", "redis", "sqlite", "mysql", "stream", "nosql", "search", "tasks", "mcp_upstream"]);
/** A queue host and a bucket are too, once rolld says where: until then only their card moves (docs/members.md, "Opening queues"). */
const hasHome = (kind: ResourceKind, home: PlacedResource["home"]) => HOMED.has(kind) || ((kind === "queue" || kind === "bucket") && home !== undefined);

/** Kinds whoever runs both projects hands over themselves. For the others rolld asks roll's admins. */
const HANDED: ReadonlySet<ResourceKind> = new Set(["postgres", "redis", "sqlite", "mysql", "stream", "nosql", "search", "mcp_upstream"]);
export const handsOver = (r: Pick<PlacedResource, "kind">, admin: boolean) => admin || HANDED.has(r.kind);
const sameOwner = (a: WorkspaceProject, b: WorkspaceProject) => (a.owner ?? "") === (b.owner ?? "");

/** Something on a project's canvas. `under`: its branches, the last ones first; they go with it. */
export type Mover = { kind: ResourceKind; ref: string; name: string; under: readonly string[] };
/** Every branch of something, and their branches, the last ones first. */
export const branchesOf = (all: readonly ResourceView[], kind: ResourceKind, ref: string): string[] => all.filter((v) => v.kind === kind && v.parent === ref && v.ref !== ref).flatMap((v) => [...branchesOf(all, kind, v.ref), v.ref]);

type Asker = {
  /** What they may do in the project it's in, once rolld has said. */
  said?: ProjectCan;
  /** One of roll's own. */
  admin: boolean;
};
const outright = (said: ProjectCan | undefined, key: string) => !said || ["yes", "product"].includes(canDo(said, key, undefined, "admin"));

/** Of the projects it's in too, the ones it can be handed to: the person manages both. */
export const homesFor = (project: WorkspaceProject, r: PlacedResource, seen: readonly WorkspaceProject[], { said, admin }: Asker) =>
  handsOver(r, admin) && hasHome(r.kind, r.home) && r.home === "here" && manages(project.role) && outright(said, resourceKey(r)) ? seen.filter((p) => manages(p.role)) : [];

/**
 * It's on the canvas and at home in no project, so nobody but roll's admins can open it. Only they can tell
 * whose it is, and make this its home. The Tasks server roll came with is everybody's. `products`: what members
 * can open at all; a home lets nobody in to the rest.
 */
export const letsIn = (project: WorkspaceProject, r: PlacedResource, { said, admin, products }: Asker & { products?: readonly string[] }) =>
  admin && hasHome(r.kind, r.home) && !!products?.includes(KIND_PRODUCT[r.kind]) && r.ref !== "default" && r.home === "nowhere" && !said?.resources[resourceKey(r)]?.members && !r.provisioning && manages(project.role) && outright(said, resourceKey(r));

/** Whose it is, on the card of what another project shares. */
export const sharedSaid = ({ org, by }: SharedFrom) => (org || by ? `Shared by ${org ? org.display_name || org.name : by}` : "Shared with this project");
/** What can be shared on its own (docs/workspace.md, "Sharing one thing"). */
const SHARED: ReadonlySet<ResourceKind> = new Set(["postgres", "redis", "sqlite", "mysql", "search", "mcp_upstream", "service"]);
/** It's this project's own, and the person manages that. */
export const sharesOut = (project: WorkspaceProject, r: PlacedResource, { said }: Pick<Asker, "said">) =>
  SHARED.has(r.kind) && !r.shared_from && (r.home === "here" || r.kind === "service") && !r.provisioning && manages(project.role) && outright(said, resourceKey(r));

/**
 * Where a card and what it stands for can go: the other projects the person runs, the same owner's first. What's at
 * home here can become another owner's. An app goes by its own way (its settings), which has one for that too.
 */
export function goesTo(project: WorkspaceProject, r: PlacedResource, projects: readonly WorkspaceProject[], { said, admin }: Asker): WorkspaceProject[] {
  // Not known yet where it's at home: its home would move along unasked.
  const home = r.home === "here" && HANDED.has(r.kind);
  if (!(admin || home || r.kind === "service") || r.shared_from || r.provisioning || (HOMED.has(r.kind) && r.home === undefined) || !manages(project.role) || !outright(said, resourceKey(r))) return [];
  const all = projects.filter((p) => p.id !== project.id && manages(p.role));
  return [...all.filter((p) => sameOwner(p, project)), ...(home && project.owner ? all.filter((p) => !sameOwner(p, project)) : [])];
}

type Named = Exclude<Said, string>;
type Uses = { /** Each opens that app. */ apps: Named[]; /** Each opens that secret. */ keys: Named[]; unread: boolean; /** A queue host's logins, without those Secrets made. `null`: not known how many. */ logins?: number | null; /** Members can't open its kind yet, wherever it's at home. */ shut?: boolean; /** What loses its login by it, in a sentence. `null`: the server can't tell. */ stops?: string | null; /** What becomes of everything that uses it, where the server says so. */ users?: Said[][] };
/** What in the project reads from it: the apps connected to it, and the names in its Secrets that come from it. What loses its login is told apart. */
export async function usesOf({ id, name: from }: WorkspaceProject, { kind, ref, name, under }: Mover, home: PlacedResource["home"], asks?: readonly MoveAsks[] | null): Promise<Uses> {
  const is = (l: { kind: string; ref: string }) => l.kind === kind && (l.ref === ref || under.includes(l.ref));
  const none = (e: { status?: number }) => (e.status === 404 ? [] : null);
  const project = encodeURIComponent(id);
  const [services, found, logins, shut, ends] = await Promise.all([
    callQuiet<Service[]>(`/v1/apps/services?project=${project}`).then((all) => all.filter((s) => s.project === id), none),
    everyFolder(id, callQuiet).then(
      (grids) => {
        const found = grids.flatMap((g) => g.rows.filter((r) => Object.values(r.cells).some((c) => c?.link && is(c.link))).map((r) => ({ key: r.key, at: `${g.path === "/" ? "" : g.path}/${r.key}` })));
        // One name in two folders is two secrets.
        return found.map(({ key, at }) => ({ at, name: found.some((o) => o.key === key && o.at !== at) ? at.slice(1) : key, href: `/dashboard/projects/${project}?card=secrets&item=${encodeURIComponent(at).replaceAll("%2F", "/")}` }));
      },
      none,
    ),
    kind === "queue" ? callQuiet<{ logins: { link: boolean }[] }>(`/v1/queues/vhosts/${encodeURIComponent(ref)}/logins`).then((own) => own.logins.filter((l) => !l.link).length, () => null) : undefined,
    callQuiet<RoleRules>("/v1/workspace/roles").then(({ products }) => !products.includes(KIND_PRODUCT[kind]), () => false),
    home === "here" ? whatStops(kind, [ref, ...under]) : undefined,
  ]);
  const lost = new Set(ends?.stops.flatMap((s) => [appOf(s.path) ?? "", `${s.path === "/" ? "" : s.path}/${s.key}`]));
  return {
    apps: (services ?? []).filter((s) => !lost.has(s.id) && (s.links?.some(is) || (kind === "repo" && s.source.kind === "repo" && s.source.repo === ref))).map((s) => ({ name: s.name, href: cardHref(id, `service:${s.id}`) })),
    keys: (found ?? []).filter((k) => !lost.has(k.at)).map(({ at: _, ...k }) => k),
    users: asks ? usersSaid(asks, (app) => app.id ?? services?.find((s) => app.project.id === id && s.name === app.name)?.id, lost) : undefined,
    unread: (!services && !asks) || !found,
    logins,
    shut,
    stops: ends && stopsSaid(ends, name, from, (id) => services?.find((s) => s.id === id)?.name),
  };
}

type App = Extract<MoveAsks["uses"][number], { what: "app" }>;
/** What becomes of what uses it, a sentence each, as the server says it before it goes. `idOf`: an app's id, to open it. `lost`: apps that are named already, as they lose their login. */
export function usersSaid(asks: readonly MoveAsks[], idOf: (app: App) => string | undefined = (app) => app.id, lost: ReadonlySet<string> = new Set()): Said[][] {
  const uses = asks.flatMap((a) => a.uses);
  const says = [...new Map(uses.map((u) => [u.project.id, u.project])).values()].flatMap((p) => {
    // One that uses a branch of it too is still one.
    const apps = new Map<string, App>();
    for (const u of uses) {
      if (u.what !== "app" || u.project.id !== p.id) continue;
      const was = apps.get(u.id ?? u.name);
      apps.set(u.id ?? u.name, was ? { ...was, keeps: was.keeps && u.keeps, copies: [...was.copies, ...u.copies] } : u);
    }
    const named = (app: App): Said => ((id) => (id ? { name: app.name, href: app.deleted ? settingsHref(p.id, "deleted") : cardHref(p.id, `service:${id}`) } : app.name))(idOf(app));
    const those = (which: (app: App) => boolean, one: string, more: string): Said[] => {
      const them = [...apps.values()].filter(which);
      return them.length ? [...fewOf(them.map((app) => ({ name: app.name, said: named(app) }))).map((s) => (typeof s === "string" ? s : s.said)), ` in ${p.name} ${them.length === 1 ? one : more}.`] : [];
    };
    const own = (goes: boolean, one: string, more: string): Said[][] =>
      [...apps.values()].flatMap((app) => {
        const envs = [...new Set(app.copies.filter((c) => c.goes === goes).map((c) => envName(c.environment)))];
        return envs.length ? [[`${few(envs)} of `, named(app), ` ${envs.length === 1 ? one : more}.`]] : [];
      });
    const logs = uses.filter((u) => u.what === "logs" && u.project.id === p.id);
    return [
      those((app) => !app.keeps && !app.deleted && !lost.has(idOf(app) ?? ""), "can't use it any more from its next start on", "can't use it any more from their next start on"),
      those((app) => app.keeps && !app.deleted, "goes on using it", "go on using it"),
      those((app) => !app.keeps && app.deleted, "is deleted, and comes back without it", "are deleted, and come back without it"),
      ...own(false, `has a copy of its own, which stays in ${p.name} with its data`, `have copies of their own, which stay in ${p.name} with their data`),
      ...own(true, "has a branch in it, which goes along with everything in it", "have branches in it, which go along with everything in them"),
      logs.length ? [logs.every((u) => u.keeps) ? `The logs of ${p.name} go on being sent there.` : `The logs of ${p.name} aren't sent there any more.`] : [],
    ];
  });
  return [...says, asks.some((a) => a.more) ? ["Apps in projects you're not in use it too."] : []].filter((s) => s.length);
}

/** The question before it goes, with everything that changes. `card`: its card leaves this canvas too. */
export function askOf(it: Mover, from: WorkspaceProject, to: WorkspaceProject, uses: Uses, { home, card }: { home: PlacedResource["home"]; card: boolean }): Said[] {
  const { apps, keys, unread, logins, shut, stops, users } = uses;
  const says: (Said | Said[] | false | "" | null | undefined)[] = [
    `Move ${it.name} to ${to.name}?`,
    rehomes(it.kind, home) && shut ? `It belongs to ${to.name} from then on. Members can't open it yet, here or there.` : rehomes(it.kind, home) ? `Everybody in ${to.name} gets in, by their role there${home === "here" ? `, and whoever is only in ${from.name} doesn't any more` : ""}.` : "Only its card moves: who can open it stays as it is.",
    rehomes(it.kind, home) && !sameOwner(from, to) && `${to.org ? `${to.org.display_name || to.org.name} pays` : "Whoever owns that project pays"} for it from then on.`,
    // Whoever has a password gets in with it, also from the project it leaves.
    rehomes(it.kind, home) && logins !== undefined && logins !== 0 && `${logins === null ? "Its logins keep" : logins === 1 ? "1 login keeps" : `${logins} logins keep`} working after the move. Check ${logins === 1 ? "it" : "them"} in Logins.`,
    stops === null ? `roll can't tell what stops working in ${from.name} by this.` : stops,
    // Whether something an app uses may get another home is the server's to say, so nothing is promised.
    ...(users ?? []),
    !users && apps.length > 0 && [...fewOf(apps), ` in ${from.name} ${rehomes(it.kind, home) ? (apps.length === 1 ? "uses" : "use") : apps.length === 1 ? "goes on using" : "go on using"} it.`],
    // The operator's own projects stand for whatever is on their canvas.
    keys.length > 0 && !!(card || from.owner) && [...fewOf(keys), ` in ${from.name}'s Secrets ${keys.length === 1 ? "comes" : "come"} from it and can't be read any more.`],
    unread && `roll couldn't read everything in ${from.name} that uses it.`,
  ];
  return says.flatMap((s, n) => (s ? [...(n ? ["\n"] : []), s].flat() : []));
}
const rehomes = (kind: ResourceKind, home: PlacedResource["home"]) => hasHome(kind, home) && home !== "elsewhere";

/** What was said yes to, by what it's about: the server moves nothing on a yes to another list. */
export type Yes = { to: ReadonlyMap<string, string>; /** Branches that don't go with it. */ stay: ReadonlySet<string> };
/** What the server says a move of it and its branches would do. `null`: one that doesn't say it. */
async function asksOf(it: Mover, to: WorkspaceProject): Promise<Map<string, MoveAsks> | null> {
  try {
    return new Map(await Promise.all([it.ref, ...it.under].map(async (ref) => [ref, await workspaceApi.homeAsks(to.id, it.kind, ref)] as const)));
  } catch (e) {
    if ([404, 405].includes((e as { status?: number }).status!)) return null;
    throw e;
  }
}
/** `goes`: it, with the branches that go with it. */
type Asks = { /** Who can open it changes with it. */ homes: boolean; ask: (goes: Mover, asks: readonly MoveAsks[] | null) => Promise<boolean>; go: (goes: Mover, yes: Yes) => Promise<void>; /** Asked before, and it didn't work. */ said?: Yes };
/** Asks once, with what the server says it does, and goes on the yes. It asks again only when something else uses it by then. Whether it went. */
export async function askThenGo(it: Mover, to: WorkspaceProject, { homes, ask, go, said }: Asks): Promise<boolean> {
  let goes = said ? { ...it, under: it.under.filter((ref) => !said.stay.has(ref)) } : it;
  for (let yes = said; ; yes = undefined) {
    if (!yes) {
      const asks = homes ? await asksOf(it, to) : null;
      // An environment's own copy stays with its app, and so does what was branched from it.
      const stay = new Set(it.under.filter((ref) => asks?.get(ref)?.refused?.code === "environment_copy").flatMap((ref) => [ref, ...branchesOf([...workspaceState().inventory.values()], it.kind, ref)]));
      goes = { ...it, under: it.under.filter((ref) => !stay.has(ref)) };
      const all = asks && [goes.ref, ...goes.under].map((ref) => [ref, asks.get(ref)!] as const);
      const no = all?.find(([, a]) => a.refused)?.[1].refused;
      if (no) throw new ApiError(no.error, 409, no.code, no);
      if (!(await ask(goes, all && all.map(([, a]) => a)))) return false;
      yes = { to: new Map(all?.flatMap(([ref, a]) => (a.yes ? [[ref, a.yes]] : []))), stay };
    }
    try {
      await go(goes, yes);
      return true;
    } catch (e) {
      if (!(e instanceof ApiError) || e.code !== "uses") throw e;
    }
  }
}
/** To another project, asked with who gets in and what stops. */
export const askToMove = (it: Mover, from: WorkspaceProject, to: WorkspaceProject, how: { home: PlacedResource["home"]; card: boolean }, go: (goes: Mover, yes: Yes) => Promise<void>, said?: Yes): Promise<boolean> =>
  askThenGo(it, to, {
    homes: rehomes(it.kind, how.home),
    ask: async (goes, asks) => confirmAction(askOf(goes, from, to, await usesOf(from, goes, how.home, asks), how), { action: `Move to ${to.name}`, danger: false }),
    go,
    said,
  });

/** Makes `to` its home, and its branches'. Should one refuse, those that went come back to `from`: all of it moves, or nothing. */
export async function handOver(it: Mover, to: WorkspaceProject, yes?: Yes, from?: WorkspaceProject, what = `Move ${it.name} to ${to.name}`): Promise<void> {
  const went: string[] = [];
  for (const ref of [...it.under, it.ref]) {
    try {
      await toDo(what, () => workspaceApi.setHome(to.id, it.kind, ref, yes?.to.get(ref)));
      went.unshift(ref);
    } catch (e) {
      // Nobody is asked about what goes back to where it was.
      if (from) for (const back of went) await workspaceApi.setHome(from.id, it.kind, back, yes?.to.size ? (await workspaceApi.homeAsks(from.id, it.kind, back).catch(() => null))?.yes : undefined).catch(() => {});
      throw e;
    }
  }
}

/** Why it didn't go, as a sentence, with what stands in the way where the server says what that is. `no`: it won't go by trying again. */
export function whyNot(e: unknown): { why: string; at?: Named; no: boolean } {
  const no = e instanceof ApiError && e.status === 409;
  const at = no ? (e.body as MoveAsks["refused"] | undefined)?.at : undefined;
  const key = at && `${at.kind}:${at.ref}`;
  return {
    // A refusal can begin with an app's name, which stays as it's written.
    why: (no ? e.message : refusalOf(e)).replace(/[.\s]*$/, "."),
    at: at && key ? { name: workspaceState().inventory.get(key)?.name ?? "it", href: cardHref(at.project, key) } : undefined,
    no,
  };
}

/** Its people are the other project's already, and its card is still here. */
export class CardStayed extends Error {}
/** Its home first, so that nobody finds a card they can't open, and then its card with those of its branches. */
export async function moveCard(it: Mover, from: WorkspaceProject, to: WorkspaceProject, yes?: Yes): Promise<void> {
  const here = (ref: string) => from.resources.find((r) => r.kind === it.kind && r.ref === ref);
  const homes = rehomes(it.kind, here(it.ref)?.home);
  if (homes)
    try {
      await handOver(it, to, yes, here(it.ref)?.home === "here" ? from : undefined);
    } catch (e) {
      // Another owner's canvas takes the card as well: what came back gets its own again, where it was.
      if (!sameOwner(from, to)) for (const r of [...it.under, it.ref].map(here)) if (r) await workspace.place(from.id, r.kind, r.ref, r.x, r.y).catch(() => {});
      throw e;
    }
  // Its card went along.
  if (homes && !sameOwner(from, to)) return void (await Promise.all([from.id, to.id].map((id) => workspace.reread(id).catch(() => {}))));
  try {
    for (const ref of [it.ref, ...it.under]) {
      if (!here(ref)) continue;
      const taken = workspaceState().projects.find((p) => p.id === to.id)?.resources ?? [];
      const spot = (taken.length > 0 && spotWithin(taken)) || freeSpot([...taken]);
      await toDo(`Move ${it.name} to ${to.name}`, () => workspace.place(to.id, it.kind, ref, spot.x, spot.y));
    }
  } catch (e) {
    throw homes ? new CardStayed(e instanceof Error ? e.message : String(e)) : e;
  }
}
