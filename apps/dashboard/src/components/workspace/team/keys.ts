import type { Environment } from "@/lib/apps-api";
import { useKnown } from "@/lib/known";
import { ApiError, call, callQuiet, type StreamKey } from "@/lib/roll-api";
import { resourceKey } from "@/lib/resource-key";
import type { BucketKeys } from "@/lib/storage-api";
import type { Stats } from "@/lib/tasks-api";
import type { PlacedResource, ResourceKind, Role, RoleRules, WorkspaceProject } from "@/lib/workspace-api";
import { manages } from "@/lib/workspace-members";
import { searchOf } from "../../resource/address";
import { opensPage } from "../../resource/page";
import { baseOf } from "../../resource/tasks/data";
import { envName } from "../../resource/service/words";
import { openedBy, type Opened } from "./opened";
import { membersPath, type Way } from "./people";
import { asksPath, type Ask } from "./role";
import { useOn } from "./runs";

/** Who made a key, as every product says it (docs/members.md, "Keys somebody made"). `null`: from before that was kept. */
type By = { kind: string; id: string; person?: string | null } | null;
/** Keys roll made for something that goes on without whoever linked it: an app, a log drain, a secret. */
const NOBODYS = ["app", "drain", "secret"];
/** A key that goes on working after whoever made it is out. */
export type MadeKey = { id: string; /** The card it opens. */ card: string; name: string; /** What it is, where that isn't plainly a key. */ kind?: string; /** `null`: never used. Left out where nobody counts. */ used?: number | null; /** What ends it. */ end: string; /** Who made it. */ maker?: string; /** When (ms). Left out where nobody says. */ made?: number };
type Listed = Omit<MadeKey, "id" | "card" | "maker"> & { by?: By; /** The only environment it opens. */ env?: string };
export type Made = { keys: MadeKey[]; /** Cards that didn't answer. */ unheard: string[]; /** Keys that don't say who made them. */ unnamed: number; /** How many keys for several buckets open one here, bucket by bucket: no bucket says who made them. */ several: number[]; /** Cards whose one password they could see, or a Tasks server's signing keys ({@link signs}). */ knows: string[]; /** What they know of the project's secrets. */ secrets?: Opened };
/** Whoever is taken out, and every role they have here themselves, one for a while too. */
export type Whose = { user: string; ways: readonly Pick<Way, "role" | "environments">[] };

const at = encodeURIComponent;
const seconds = (s: number) => (s < 1e11 ? s * 1000 : s);
/** What ends a key, by what it opens: the product's own route. */
export const endOf = {
  tasks: (ref: string, id: string) => `${baseOf(ref)}/api-keys/${at(id)}`,
  search: (ref: string, id: string) => `/v1/search/clusters/${at(ref)}/keys/${at(id)}`,
  /** A search key for a web page. */
  browser: (ref: string, id: string) => `/v1/search/clusters/${at(ref)}/browser-keys/${at(id)}`,
  stream: (ref: string, id: string) => `/v1/streams/${at(ref)}/keys/${at(id)}`,
  /** A login of a queue host, with its keys for the HTTP API and what it sends on. */
  queue: (ref: string, id: string) => `/v1/queues/vhosts/${at(ref)}/logins/${at(id)}`,
  bucket: (ref: string, id: string) => `/v1/storage/buckets/${at(ref)}/keys/${at(id)}`,
  /** An environment's deploy address, by the environment's name. `which` ends that one only, not one made since. */
  deploy: (ref: string, id: string, which?: string | null) => `/v1/apps/services/${at(ref)}/environments/${at(id)}/hook${which ? `?id=${at(which)}` : ""}`,
};
/** Streams and queues name the person, or `token:…` where nobody stands behind the token. */
const byOf = (made?: string | null): By | undefined => (made ? { kind: made.startsWith("token:") ? "token" : "person", id: made } : (made as null | undefined));
/** Each product's own list, for the kinds whose keys outlast the person. The rest end by themselves or have one password. */
const lists: { [K in PlacedResource["kind"]]?: (ref: string) => Promise<{ keys: Listed[]; several?: number }> } = {
  tasks: async (ref) => {
    const all = await callQuiet<{ id: string; name: string; created_at: number; last_used_at?: number; by?: By }[]>(`${baseOf(ref)}/api-keys`);
    return { keys: all.map((k) => ({ name: k.name, used: k.last_used_at ?? null, end: endOf.tasks(ref, k.id), made: k.created_at, by: k.by })) };
  },
  search: async (ref) => {
    const { keys } = await callQuiet<{ keys: { id: string; name: string; kind: "key" | "browser"; created_at: number; by: By }[] }>(`/v1/search/clusters/${at(ref)}/keys`);
    return { keys: keys.map((k) => ({ name: k.name, kind: k.kind === "browser" ? "for a web page" : undefined, end: endOf[k.kind === "browser" ? "browser" : "search"](ref, k.id), made: seconds(k.created_at), by: k.by })) };
  },
  bucket: async (ref) => {
    const { keys, others } = await callQuiet<BucketKeys>(`/v1/storage/buckets/${at(ref)}/keys`);
    return { keys: keys.map((k) => ({ name: k.name, used: k.last_used_at && seconds(k.last_used_at), end: endOf.bucket(ref, k.id), made: seconds(k.created_at), by: k.by })), several: others };
  },
  stream: async (ref) => {
    const keys = await callQuiet<StreamKey[]>(`/v1/streams/${at(ref)}/keys`);
    return { keys: keys.map((k) => ({ name: k.label || k.username, end: endOf.stream(ref, k.username), made: seconds(k.created_at), by: byOf(k.made_by) })) };
  },
  queue: async (ref) => {
    const { logins } = await callQuiet<{ logins: { name: string; link: boolean; made_by: string | null; made_ms?: number | null }[] }>(`/v1/queues/vhosts/${at(ref)}/logins`);
    return { keys: logins.filter((l) => !l.link).map((l) => ({ name: l.name, kind: "login", end: endOf.queue(ref, l.name), made: l.made_ms ?? undefined, by: byOf(l.made_by) })) };
  },
  service: async (ref) => {
    const environments = await callQuiet<Environment[]>(`/v1/apps/services/${at(ref)}/environments`);
    return { keys: (environments as (Environment & { hook_id?: string | null; hook_by?: By })[]).filter((e) => e.hook).map((e) => ({ name: "Deploy address", kind: envName(e.name), env: e.name, end: endOf.deploy(ref, e.name, e.hook_id), by: e.hook_by })) };
  },
};

const personOf = (by: NonNullable<By>) => (by.kind === "person" ? by.id : by.person);
/** Whether one of them ever asked for a branch's connection string: a role they had before leaves only that. */
async function asked(ref: string, users: string[]) {
  const by = users.length === 1 ? `by=${at(users[0])}&` : "";
  for (let cursor: string | null = "", pages = 0; cursor !== null && pages < 5; pages++) {
    const page: { rows: { how: string; refused: boolean; by?: By }[]; next: string | null } = await callQuiet(`/v1/projects/${at(ref)}/opened?${by}limit=200${cursor && `&cursor=${at(cursor)}`}`);
    if (page.rows.some((r) => r.how === "app-role" && !r.refused && (by || (r.by && users.includes(personOf(r.by) ?? ""))))) return true;
    cursor = page.next;
    // More than this reads for several people at once: they may know it, so it's named.
    if (!by && cursor !== null && pages === 4) return true;
  }
  return false;
}
/** Databases with one password for everybody, and who may see it (docs/members.md, "What changes for each product"). */
const shared: { [K in ResourceKind]?: (ref: string, roles: readonly Role[], users: string[]) => Promise<boolean> } = {
  postgres: async (ref, roles, users) => roles.some(manages) || asked(ref, users),
  redis: async (ref, roles) => roles.some(manages) || (roles.includes("developer") && !(await callQuiet<{ protected: boolean }>(`/v1/redis/databases/${at(ref)}`)).protected),
  search: async (_, roles) => roles.some(manages),
  // Only an admin: no environment a developer reads has them (a preview has its own server's). The first server is the operator's.
  tasks: async (ref, roles) => ref !== "default" && roles.some(manages) && (await callQuiet<RoleRules>("/v1/workspace/roles")).products.includes("tasks"),
};
/** It has signing keys, not a password: whoever knows them can send apps calls that look like its own. */
export const signs = (card: string) => card.startsWith("tasks:");
/** The pages these had before, for as long as their cards don't open one. */
const before: { [K in ResourceKind]?: (ref: string) => string } = {
  postgres: (ref) => `/dashboard/databases?project=${at(ref)}`,
  redis: (ref) => `/dashboard/redis/${at(ref)}`,
  search: (ref) => `/dashboard/search/${at(ref)}`,
};
/** Where a new password is made ("Who can use it" in its settings), or signing keys are switched. */
export function passwordAt(project: string, card: string): string | undefined {
  const cut = card.indexOf(":");
  const kind = card.slice(0, cut) as ResourceKind;
  if (!opensPage(kind)) return before[kind]?.(card.slice(cut + 1));
  // Switching keys has a deploy in between, so its page explains it and no button here does it.
  return `/dashboard/projects/${at(project)}${searchOf({ card, place: "settings", item: signs(card) ? "signing" : kind === "postgres" ? "who" : undefined })}`;
}
/** When its password or signing keys were last changed, asked of the kinds that say so. Nothing while the keys are to be switched once more. */
export const changedAt: { [K in ResourceKind]?: (ref: string) => Promise<number | null | undefined> } = {
  search: async (ref) => (await callQuiet<{ password_rotated_at: number | null }>(`/v1/search/clusters/${at(ref)}`)).password_rotated_at,
  tasks: async (ref) => {
    const { signing } = await callQuiet<Pick<Stats, "signing">>(`${baseOf(ref)}/stats`);
    return signing?.again ? undefined : signing?.changed_at;
  },
};

/** From how many keys on one press ticks them all. */
export const MANY = 4;
/** How many cards are asked at once. */
const LANES = 8;

const none: { keys: Listed[]; several?: number } = { keys: [] };
/** What this person can't look into isn't theirs to be told about, and a rolld from before the list (405) has nothing to say. */
function unlessTheirs(e: unknown) {
  if (e instanceof ApiError && [403, 404, 405].includes(e.status)) return none;
  throw e;
}
/** What goes on opening something in the project once all of `who` are out. `only`: of the keys, these, and nothing of what they know. */
export async function madeBy(who: readonly Whose[], resources: readonly PlacedResource[], only?: (k: Listed) => boolean): Promise<Made> {
  const made: Made = { keys: [], unheard: [], unnamed: 0, several: [], knows: [] };
  const users = who.map((w) => w.user);
  const roles = who.flatMap((w) => w.ways.map((x) => x.role));
  const cards = resources.filter((r) => lists[r.kind] || (!only && shared[r.kind]));
  const heard: { [card: string]: MadeKey[] } = {};
  const known = new Set<string>();
  const next = cards.values();
  await Promise.all(
    Array.from({ length: LANES }, async () => {
      for (const r of next) {
        const card = resourceKey(r);
        try {
          const [{ keys: all, several }, knows] = await Promise.all([lists[r.kind]?.(r.ref).catch(unlessTheirs) ?? none, only ? false : shared[r.kind]?.(r.ref, roles, users).catch((e) => (unlessTheirs(e), false))]);
          const keys = only ? all.filter(only) : all;
          if (several) made.several.push(several);
          if (knows) known.add(card);
          made.unnamed += keys.filter((k) => k.by === null).length;
          heard[card] = keys.flatMap(({ by, env: _, ...k }) => {
            const maker = by && !NOBODYS.includes(by.kind) ? personOf(by) : undefined;
            return maker && users.includes(maker) ? [{ ...k, id: k.end, card, maker }] : [];
          });
        } catch {
          made.unheard.push(card);
        }
      }
    }),
  );
  made.keys = cards.flatMap((r) => heard[resourceKey(r)] ?? []);
  made.knows = cards.map(resourceKey).filter((c) => known.has(c));
  return made;
}

/** The keys somebody made while they had a role for a while. One that says neither who made it nor when is counted, never left out. */
export const madeWhile = ({ user, environment, granted_at, until, ended_at }: Pick<Ask, "user" | "environment" | "granted_at" | "until" | "ended_at">, resources: readonly PlacedResource[]) =>
  madeBy([{ user, ways: [] }], resources, (k) => {
    // Some say when only to the second.
    const [from, to] = [seconds(Math.floor((granted_at ?? 0) / 1000)), ended_at ?? until ?? Infinity];
    return k.made === undefined ? !environment || !k.env || k.env === environment : k.made >= from && k.made <= to;
  });

/** Everybody with the roles they had here for a while too, those that are over as well: what they saw then they may still know. */
export async function withPast(project: string, who: readonly Whose[]): Promise<Whose[]> {
  return Promise.all(
    who.map(async (w) => {
      // Only this person's are read here.
      const had = await callQuiet<Ask[]>(`${asksPath(project)}&user=${at(w.user)}`).catch((e) => (unlessTheirs(e), []));
      const past = had.filter((a) => a.user === w.user && a.granted_at && !a.thing).map((a) => ({ role: a.role as Role, environments: a.environment ? [a.environment] : null }));
      return { ...w, ways: [...w.ways, ...past] };
    }),
  );
}

/** How the project's secrets, and the roles for a while, are named among what didn't answer. */
export const SECRETS = "secrets";
export const ROLES_HAD = "roles";
export function useMade(project: WorkspaceProject, who: readonly Whose[]) {
  const on = useOn(project);
  const read = async (): Promise<Made> => {
    const all = await withPast(project.id, who).catch(() => null);
    const [made, secrets] = await Promise.all([madeBy(all ?? who, on), openedBy(project.id, all ?? who).catch(() => null)]);
    const unheard = [...made.unheard, ...(secrets === null ? [SECRETS] : []), ...(all ? [] : [ROLES_HAD])];
    return { ...made, unheard, secrets: secrets ?? undefined };
  };
  return useKnown<Made>(`${membersPath(project.id)}/${who.map((w) => at(w.user)).join()}?keys=${who.map((w) => w.ways.map((x) => x.role + (x.environments?.join("+") ?? "")).join()).join(";")}`, { read });
}

/** Ends keys, or roles for a while, and answers those that still work. One that's gone already is ended: an address another one replaced (`stale`), a role that's over (`ended`). */
export async function endKeys<T extends { end: string }>(keys: readonly T[]): Promise<T[]> {
  const went = await Promise.all(keys.map((k) => call("DELETE", k.end).then(() => true, (e) => e instanceof ApiError && ([404, 410].includes(e.status) || e.code === "stale" || e.code === "ended"))));
  return keys.filter((_, i) => !went[i]);
}
