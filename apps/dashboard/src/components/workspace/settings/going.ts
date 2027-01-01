import { useSyncExternalStore } from "react";
import type { Logo } from "@/lib/logos";
import { toDo } from "@/lib/reauth";
import { callQuiet } from "@/lib/roll-api";
import { canDo, workspaceApi, type PlacedResource, type ProjectCan, type ResourceKind, type WorkspaceProject } from "@/lib/workspace-api";
import { stands } from "@/lib/resource-key";
import { KIND_LABEL, resourceKey, type ResourceView } from "@/lib/workspace-resources";
import { refreshInventory, workspace, workspaceState } from "@/lib/workspace-store";
import { refusalOf } from "../../resource/service/words";
import { saysOf } from "../canvas/facts";
import { branchesOf, handsOver, homesFor } from "../moving";
import { few } from "./words";

/** One thing on the canvas of a project that's about to be deleted. */
export type Thing = {
  key: string;
  kind: ResourceKind;
  ref: string;
  name: string;
  logo?: Logo;
  /** "2.6 GB stored" */
  size?: string;
  /** Its branches, the last ones first: they go before it. */
  under: string[];
  /** "Stays with acme": it isn't this project's, so nothing ever deletes it from here. The project goes all the same. */
  stays?: string;
  /** It stays unless somebody ticks it: nobody can tell who else uses it. */
  ask?: true;
  /** What to know about it before that. */
  note?: string;
  /** It's at home nowhere, and only this canvas shows it. */
  lone?: true;
  /** Why it can't be deleted from here, which somebody has to see to before anything goes. */
  held?: string;
  /** Only the server knows of it: there's no page of it for this person. */
  unseen?: true;
  /** The projects it's in too that it could be handed to: then it stays with that one. */
  homes?: readonly WorkspaceProject[];
};

/** What uses something goes before what it uses, and what holds the most goes last. */
const ORDER: ResourceKind[] = ["ci", "service", "mcp_upstream", "tasks", "queue", "stream", "repo", "search", "redis", "sqlite", "nosql", "mysql", "postgres", "bucket"];

/**
 * Whose it is, for something that isn't this project's alone. Being on its canvas proves nothing: only what
 * rolld says is at home here, and is on no other project's canvas, goes with it.
 */
function whose(r: PlacedResource, others: readonly WorkspaceProject[], told: boolean): Pick<Thing, "stays" | "held" | "ask" | "note" | "lone"> | undefined {
  // The code is its owner's, whichever project deploys it.
  if (r.kind === "repo") return { stays: `Stays with ${r.ref.split("/")[0]}` };
  if (r.kind === "ci") return { stays: "Its jobs go on running on roll" };
  if (r.shared_from) return { stays: "Stays, it's only shared with this project" };
  const seen = inToo(r, others).map((p) => p.name);
  const too = seen.length ? `in ${few(seen)} too` : r.shared ? "on another project's canvas too" : undefined;
  if (r.home === "elsewhere") return { stays: seen.length ? `Stays, it's in ${few(seen)}` : `Stays, it's ${too ?? "another project's"}` };
  // Its home is here: without the project nobody in the other one could open it any more.
  if (r.home === "here") return too ? { held: `It's ${too}, so it stays` } : undefined;
  const named = NAMED.has(r.kind);
  if (!told && !named) return { held: "roll can't say yet whether it's only this project's" };
  if (too) return { stays: `Stays, it's ${too}` };
  if (!named) return { stays: "Stays, roll can't say whose it is", lone: true };
  // They go by a name and can have no home, so apps that no canvas knows of may use them.
  return { stays: "Stays", lone: true, note: `${r.shared === false ? "It isn't on another canvas, but other" : "Other"} apps may use it`, ...(r.shared === false && { ask: true }) };
}
/** What the server says is at home in a project, also what no canvas and no list shows whoever asks. */
export type Home = { kind: ResourceKind; ref: string; name: string };
export const homesPath = (id: string) => `/v1/workspace/projects/${encodeURIComponent(id)}/homes`;
/** Null: this server has no such list, and refuses the delete itself while something is left. */
export const homesOf = (id: string) =>
  callQuiet<Home[]>(homesPath(id)).catch((e) => {
    if (e instanceof Error && "status" in e && e.status === 404) return null;
    throw e;
  });
/** What's this project's without a card on its canvas, as far as this person can see it: by its product's own word, or the server's list. */
const cardlessOf = (project: WorkspaceProject, inventory: ReadonlyMap<string, ResourceView>, homes: readonly Home[] | null | undefined): PlacedResource[] => {
  const placed = new Set(project.resources.map(resourceKey));
  const homed = new Set((homes ?? []).map(resourceKey));
  const its = (key: string) => inventory.get(key)?.project === project.id || homed.has(key);
  // A branch goes with what it's a branch of, unless that one is another project's by now.
  const under = ({ kind, parent }: ResourceView) => !!parent && (placed.has(`${kind}:${parent}`) || its(`${kind}:${parent}`));
  return [...inventory.values()].filter((v) => !placed.has(resourceKey(v)) && its(resourceKey(v)) && !under(v)).map(({ kind, ref }) => ({ kind, ref, x: 0, y: 0, added_at: 0, home: "here", shared: false }));
};
/** Of what's at home in a project, what the list doesn't name: neither itself nor as a branch of something. */
const unnamed = (homes: readonly Home[] | null | undefined, things: readonly Thing[]) => (homes ?? []).filter((h) => !things.some((t) => t.key === resourceKey(h) || (t.kind === h.kind && t.under.includes(h.ref))));
/** Why nothing may be deleted by a list somebody read a while ago: something is at home here that it doesn't name, or nobody can say. */
export function turnedUp(homes: readonly Home[] | null | undefined, things: readonly Thing[]): string | undefined {
  if (homes === undefined) return "roll couldn't read just now what belongs to it";
  const more = unnamed(homes, things);
  return more.length ? `${few(more.map((h) => h.name))} ${more.length === 1 ? "isn't" : "aren't"} in the list above and ${more.length === 1 ? "belongs" : "belong"} to it too` : undefined;
}
const inToo = (r: PlacedResource, others: readonly WorkspaceProject[]) => others.filter((p) => p.resources.some((o) => resourceKey(o) === resourceKey(r) && !o.shared_from));
const NAMED: ReadonlySet<ResourceKind> = new Set(["bucket", "queue"]);

type Known = Pick<ReturnType<typeof workspaceState>, "projects" | "inventory"> & {
  off?: ReadonlySet<ResourceKind>;
  unread?: ReadonlySet<ResourceKind>;
  /** Whether this rolld says where things are at home. */
  told: boolean;
  /** What whoever asks may do here, once rolld has said. */
  said?: ProjectCan;
  /** Whoever asks is one of roll's admins. */
  admin?: boolean;
  /** Why a bucket can't go along, by its name, once each was asked. */
  locked?: ReadonlyMap<string, string>;
  /** What the server says is at home here, where it has such a list. */
  homes?: readonly Home[] | null;
};
/** Everything that's in a project, in the order it goes, with what's known to stand in the way before anything is asked. */
export function thingsOf(project: WorkspaceProject, { projects, inventory, off, unread, told, said, admin = false, locked, homes }: Known): Thing[] {
  const all = [...inventory.values()];
  const others = projects.filter((p) => p.id !== project.id);
  const elsewhere = (key: string) => others.filter((p) => p.resources.some((r) => resourceKey(r) === key)).map((p) => p.name);
  const cardless = cardlessOf(project, inventory, homes);
  const homed = (key: string) => homes?.find((h) => resourceKey(h) === key);
  const unseen = { held: "You can't see it, so you can't delete it", unseen: true } as const;
  const things = [...project.resources, ...cardless].map((r): Thing => {
    const key = resourceKey(r);
    const view = stands(r) ? inventory.get(key) : undefined;
    const here = view && view.state !== "missing" ? view : undefined;
    const under = here ? branchesOf(all, r.kind, r.ref) : [];
    const thing: Thing = {
      key,
      kind: r.kind,
      ref: r.ref,
      name: view?.name ?? homed(key)?.name ?? r.ref,
      logo: view?.logo,
      size: here && saysOf({ type: "placed", key, x: 0, y: 0, view: here }, null)?.figure?.join(r.kind === "service" ? ", " : " "),
      under,
      ...(cardless.includes(r) && { note: "It isn't on the canvas" }),
    };
    const not = whose(r, others, told);
    // Nobody can delete or move what's gone, so it holds nothing up.
    if (!here && !homed(key) && !off?.has(r.kind) && !unread?.has(r.kind) && (!not?.stays || not.ask)) return { ...thing, stays: "Isn't there any more, or you can't see it", lone: not?.lone };
    if (not && !not.ask) {
      const homes = not.held && here ? homesFor(project, r, inToo(r, others), { said, admin: true }) : [];
      return { ...thing, ...not, ...(homes.length > 0 && (handsOver(r, !!admin) ? { homes } : { held: `${not.held}. Only roll's admins can move it for now` })) };
    }
    if (!here && !off?.has(r.kind) && !unread?.has(r.kind)) return { ...thing, ...unseen };
    if (r.kind === "tasks" && r.ref === "default") return { ...thing, stays: "Stays, it's the one roll came with" };
    const cant = () => {
      if (off?.has(r.kind)) return "This roll doesn't run it now";
      if (unread?.has(r.kind)) return "roll couldn't read it just now";
      if (r.provisioning?.state === "creating") return "It's still being made";
      const may = !said ? "yes" : canDo(said, key, undefined, "delete");
      if (may === "unread") return "roll couldn't read it just now";
      if (may === "ask") return "Somebody has to say yes first, on its own page";
      if (may === "no") return "You may not delete it";
      if (r.kind === "bucket" && (!locked || locked.has(r.ref))) return locked?.get(r.ref) ?? "roll couldn't read yet whether its files are locked";
      const used = under.map((u) => [u, elsewhere(resourceKey({ kind: r.kind, ref: u }))] as const).find(([, by]) => by.length);
      return used && `Its branch ${inventory.get(resourceKey({ kind: r.kind, ref: used[0] }))?.name ?? used[0]} is in ${few(used[1])}`;
    };
    const why = cant();
    // What stays anyway holds nothing up: it only can't be ticked.
    if (not) return why ? { ...thing, ...not, ask: undefined, note: why } : { ...thing, ...not };
    return why ? { ...thing, held: why } : thing;
  });
  things.push(...unnamed(homes, things).map((h): Thing => ({ key: resourceKey(h), kind: h.kind, ref: h.ref, name: h.name, under: [], ...unseen, ...(off?.has(h.kind) ? { held: "This roll doesn't run it now" } : unread?.has(h.kind) && { held: "roll couldn't read it just now" }) })));
  const depth = (t: Thing) => things.filter((o) => o.kind === t.kind && o.under.includes(t.ref)).length;
  return things.sort((a, b) => ORDER.indexOf(a.kind) - ORDER.indexOf(b.kind) || depth(b) - depth(a) || a.name.localeCompare(b.name));
}

/** Of these buckets, the ones that can't go along, and why. Asked before anything goes: a bucket is the last of all to say no. */
export async function lockedOf(buckets: readonly string[]): Promise<ReadonlyMap<string, string>> {
  const { storageApi } = await import("@/lib/storage-api");
  const all = await Promise.all(buckets.map((b) => storageApi.bucket(b, true)));
  return new Map(
    all.flatMap((b): [string, string][] => {
      if (b.access_points?.length) return [[b.name, "It has access points, so delete it on its own page"]];
      if (b.locked) return [[b.name, "Something in it is locked, so it can't be deleted yet"]];
      // Too much in it to look at all of it, or an older server, which doesn't say.
      return b.locked !== false && b.object_lock && (b.objects > 0 || b.versions > 0) ? [[b.name, "Its files can be locked, so delete it on its own page"]] : [];
    }),
  );
}

/** Each kind's own delete, with its own reasons to say no. A repository has none here: it's never the project's to delete. Loaded before it's asked, so a sign-in it wants knows what it's for. */
const deletes: Record<Exclude<ResourceKind, "repo" | "ci">, () => Promise<(ref: string) => Promise<unknown>>> = {
  service: () => import("@/lib/apps-api").then((m) => m.appsApi.remove),
  mcp_upstream: () => import("@/lib/mcp-gateway-api").then((m) => m.gatewayApi.remove),
  tasks: () => import("@/lib/tasks-servers").then((m) => m.tasksServersApi.remove),
  queue: () => import("@/lib/queues-api").then((m) => m.qapi.deleteVhost),
  stream: () => import("@/lib/roll-api").then((m) => m.streams.remove),
  search: () => import("@/lib/search-api").then((m) => m.searchApi.remove),
  sqlite: () => import("@/lib/sqlite-api").then((m) => m.sqliteApi.remove),
  mysql: () => import("@/lib/mysql-api").then((m) => m.mysqlApi.remove),
  redis: () => import("@/lib/redis-api").then((m) => m.redisApi.remove),
  nosql: () => import("@/lib/nosql-api").then((m) => m.nosqlApi.remove),
  postgres: () => import("@/lib/roll-api").then((m) => m.api.deleteProject),
  bucket: () => import("@/lib/storage-api").then((m) => (name: string) => m.storageApi.deleteBucket(name, true)),
};
/** It's still there. A second delete of an app that's deleted already would be for good. */
const there = (kind: ResourceKind, ref: string) => workspaceState().inventory.has(resourceKey({ kind, ref }));
async function remove(kind: ResourceKind, ref: string, title: string) {
  if (kind === "repo") throw new Error("A repository is deleted in its own settings");
  if (kind === "ci") throw new Error("CI is moved back in the repository's workflows, on GitHub");
  const run = await deletes[kind]();
  if (workspaceState().unread?.has(kind)) throw new Error("roll couldn't read it just now");
  if (!there(kind, ref)) return;
  try {
    await toDo(title, () => run(ref));
  } catch (e) {
    if (!(e instanceof Error && "status" in e && e.status === 404)) throw e;
    // Somebody else deleted it meanwhile, or it can't be seen any more, which isn't the same.
    await refreshInventory();
    if (there(kind, ref)) throw e;
  }
  workspace.forget(kind, ref);
}

const KEPT = "roll.deleting.";
/** What's meant to go, kept in this browser until it's gone: the tab may be closed halfway. */
function keep(id: string, keys?: readonly string[]) {
  try {
    if (keys) localStorage.setItem(KEPT + id, JSON.stringify(keys));
    else localStorage.removeItem(KEPT + id);
  } catch {
    // Then nothing says so later. The canvas still shows what's left.
  }
}
/** A project whose tab was closed while it was being deleted. */
export type CutOff = { meant: readonly string[]; gone: number };
export function cutOff({ id, resources }: WorkspaceProject, inventory: ReadonlyMap<string, ResourceView>): CutOff | undefined {
  try {
    const meant: unknown = JSON.parse(localStorage.getItem(KEPT + id) ?? "null");
    if (!Array.isArray(meant)) return;
    const gone = meant.filter((key) => !inventory.has(key) || (inventory.get(key)!.project !== id && !resources.some((r) => resourceKey(r) === key))).length;
    return gone ? { meant, gone } : undefined;
  } catch {
    return;
  }
}

/** A project on its way out. It goes on while its settings are closed. */
export type Job = {
  things: readonly Thing[];
  gone: ReadonlySet<string>;
  /** What's being deleted: a thing's key, or the project itself. Nothing: it stopped. */
  now?: string;
  /** Why it stopped, and at what. `look`: the list isn't what somebody said yes to any more, so they read it again first. */
  no?: { key?: string; why: string; look?: true };
};
const jobs = new Map<string, Job>();
const listeners = new Set<() => void>();
const put = (id: string, job?: Job) => {
  if (job) jobs.set(id, job);
  else jobs.delete(id);
  listeners.forEach((l) => l());
};
const subscribe = (l: () => void) => {
  listeners.add(l);
  return () => void listeners.delete(l);
};
export const useJob = (id: string) => useSyncExternalStore(subscribe, () => jobs.get(id), () => undefined);
/** Somebody read why it stopped, and leaves it at that. */
export function forgetJob(id: string) {
  if (jobs.get(id)?.now) return;
  keep(id);
  put(id);
}
const stay = (e: BeforeUnloadEvent) => e.preventDefault();

/**
 * Deletes the project itself. rolld refuses while it's the only one to show something that's at home nowhere
 * (`homes.rs`): the cards of what stays come off first, and go back where they were when it says no all the same.
 */
export async function deleteProject({ id, name }: WorkspaceProject, things: readonly Thing[]): Promise<void> {
  const lone = new Set(things.flatMap((t) => (t.stays && t.lone ? [t.key] : [])));
  const taken: PlacedResource[] = [];
  try {
    for (const r of workspaceState().projects.find((p) => p.id === id)?.resources ?? []) {
      if (!lone.has(resourceKey(r))) continue;
      await workspace.unplace(id, r.kind, r.ref);
      taken.push(r);
    }
    await toDo(`Delete ${name}`, () => workspace.removeProject(id, name));
  } catch (e) {
    for (const r of taken) await workspace.place(id, r.kind, r.ref, r.x, r.y).catch(() => {});
    throw e;
  }
}

/**
 * Deletes everything `things` says goes, one after the other, and the project once nothing is left. At the
 * first no it stops, and what's left stays, the project too. Started again it goes on from there.
 */
export async function deleteAll(project: WorkspaceProject, things: readonly Thing[]): Promise<boolean> {
  if (jobs.get(project.id)?.now) return false;
  window.addEventListener("beforeunload", stay);
  try {
    // One tab at a time: a second delete of an app is for good.
    const alone = (lock: Lock | null) => (lock ? run(project, things) : (put(project.id, { things, gone: new Set(), no: { why: "Another tab is deleting it" } }), false));
    return await (navigator.locks?.request(KEPT + project.id, { ifAvailable: true }, alone) ?? run(project, things));
  } finally {
    window.removeEventListener("beforeunload", stay);
  }
}
async function run(project: WorkspaceProject, things: readonly Thing[]): Promise<boolean> {
  const { id } = project;
  const before = jobs.get(id);
  const gone = new Set(before?.gone);
  // Those that went on an earlier try stay listed.
  const shown = [...(before?.things.filter((t) => gone.has(t.key)) ?? []), ...things.filter((t) => !gone.has(t.key))];
  const step = (now: string) => put(id, { things: shown, gone: new Set(gone), now });
  step(shown.find((t) => !t.stays && !gone.has(t.key))?.key ?? id);
  keep(id, shown.filter((t) => !t.stays).map((t) => t.key));
  // The answer to the last one of an earlier try may be all that got lost.
  await refreshInventory().catch(() => {});
  // Whose each is as rolld has it now: the question may have stood there for a while.
  const fresh = await workspaceApi.project(id).catch(() => undefined);
  const stop = (why: string, key?: string, look?: true) => (put(id, { things: shown, gone: new Set(gone), no: { key, why, look } }), false);
  const homes = await homesOf(id).catch(() => undefined);
  const more = turnedUp(homes, shown);
  if (more) return stop(more, undefined, true);
  for (const t of shown) {
    if (t.stays || gone.has(t.key)) continue;
    step(t.key);
    const card = fresh && [...fresh.resources, ...cardlessOf(fresh, workspaceState().inventory, homes)].find((r) => resourceKey(r) === t.key);
    // Off the canvas and not there any more either: an earlier try deleted it, and only the answer got lost.
    if (!card && (!fresh || there(t.kind, t.ref))) return stop(fresh ? "Somebody took it off the canvas meanwhile" : "roll couldn't read whose it is just now", t.key);
    const not = card && whose(card, workspaceState().projects.filter((p) => p.id !== id), true);
    if (not && !(t.ask && not.ask)) return stop(not.held ?? not.stays!, t.key);
    try {
      for (const ref of [...t.under, t.ref]) await remove(t.kind, ref, `Delete ${t.name}`);
    } catch (e) {
      return stop(refusalOf(e), t.key);
    }
    gone.add(t.key);
  }
  step(id);
  // Put here by somebody else while this went on: nobody said that it may go.
  const now = workspaceState();
  const since = (now.projects.find((p) => p.id === id)?.resources ?? []).map(resourceKey).filter((key) => !shown.some((t) => t.key === key));
  if (since.length) return stop(`${few(since.map((key) => now.inventory.get(key)?.name ?? KIND_LABEL[key.split(":")[0] as ResourceKind]))} came into it meanwhile`, undefined, true);
  try {
    await deleteProject(project, shown);
  } catch (e) {
    return stop(refusalOf(e));
  }
  keep(id);
  put(id);
  return true;
}
