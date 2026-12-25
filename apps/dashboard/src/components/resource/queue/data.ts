import { createContext, useContext, useEffect, useMemo, useState } from "react";
import { ahead, sameEyes, setKnown, useKnown, type Heard } from "@/lib/known";
import type { Binding, Channel, Connection, Exchange as Kept, Permission, Policy, Queue, QueueDetail, QueuePoint, Usage, User, VHost, VHostCredentials } from "@/lib/queues-api";
import { ApiError, call, callQuiet } from "@/lib/roll-api";
import { SPAN, type Bill, type Series } from "../numbers";
import { missing } from "../stream/data";
import { some, waitingIn } from "./words";

/** The routes are crates/mq-control/src/api.rs. Nothing here asks for a message: only `messages.tsx` does, when somebody presses for it. */
export const all = "/v1/queues";
export const at = (host: string) => `${all}/vhosts/${encodeURIComponent(host)}`;
export const queueAt = (host: string, queue: string) => `${at(host)}/queues/${encodeURIComponent(queue)}`;

export type Host = VHost;
type Its = Pick<Host, "ref" | "name">;
/** What its card and its paths name it by. A server from before hosts had one says no `ref`, and has no lists of one host's own. */
const refOf = (host: Its) => host.ref ?? host.name;
/** What only whoever runs this roll is told: nothing to anybody else, who isn't asked about it again. */
const shut = new Map<string, () => boolean>();
export async function operators<T>(path: string): Promise<T | null> {
  if (shut.get(path)?.()) return null;
  return callQuiet<T>(path).catch((e) => {
    if (!(e instanceof ApiError) || (e.status !== 403 && e.status !== 404)) throw e;
    shut.set(path, sameEyes());
    return null;
  });
}
/** The list says how each host is and wakes none. A server in development has the password in the address: it isn't kept. */
export async function hosted(host: string): Promise<Host> {
  const it = (await callQuiet<Host[]>(`${all}/vhosts`)).find((v) => refOf(v) === host);
  if (!it) throw new ApiError("It isn't here any more", 404);
  remember(host, { flow: { t: Date.now() / 1000, in: it.rates.publish, out: it.rates.deliver } });
  return { ...it, amqp_url: it.amqp_url.replace(/^(\w+:\/\/[^:@/]*):[^@/]*@/, "$1@") };
}
export const useHost = (host: string) => useKnown<Host>(at(host), { every: 10_000, read: () => hosted(host) });

/** Queues whose last five minutes are read each time: those nobody reads, then the fullest. */
export const most = 24;
/** Queues the overview has room for. */
export const room = 5;
export type Lately = readonly QueuePoint[];
/** `failed_key`: the queue its failed messages go to, where a rule says it and not the queue itself. */
export type Listed = Queue & { failed_key?: string };
export type Queues = { list: readonly Listed[]; /** The last five minutes of some, by name. */ lately: Readonly<Record<string, Lately>> };
/** Of these somebody may have to do something. A stream keeps what was read, and an exclusive queue is its own connection's. */
export const works = (q: Queue) => q.type !== "stream" && !q.exclusive;
/** Failed messages that nobody takes care of by themselves. */
export const holdsFailed = (q: Queue) => q.is_dlq && !q.consumers;
/** The list says that failed messages go straight to a queue, but not to which one where a rule sets that. */
async function withKeys(host: Its, list: Queue[]): Promise<Listed[]> {
  const ruled = (q: Queue) => q.dead_letter_exchange === "" && !q.arguments["x-dead-letter-routing-key"] && !!q.policy;
  if (!list.some(ruled)) return list;
  const rules = await rulesOf(host).catch(() => []);
  return list.map((q) => {
    const key = ruled(q) && rules.find((p) => p.name === q.policy)?.definition["dead-letter-routing-key"];
    return typeof key === "string" ? { ...q, failed_key: key } : q;
  });
}
/** `short`: the last minutes only of those that could be stuck or growing, for whoever wants to know no more than that. */
export async function queues(it: Its, short = false): Promise<Queues> {
  const host = refOf(it);
  const list = await withKeys(it, await callQuiet<Queue[]>(`${at(host)}/queues`));
  remember(host, { held: { t: Date.now() / 1000, waiting: waitingIn(list).waiting } });
  const waits = list.filter((q) => works(q) && q.messages_ready && !(short && (holdsFailed(q) || (q.consumers && q.messages_ready < some)))).sort((a, b) => Number(!b.consumers) - Number(!a.consumers) || b.messages_ready - a.messages_ready);
  const busy = short ? [] : [...list].sort((a, b) => b.rates.publish - a.rates.publish).slice(0, room);
  const rest = [...new Set([...waits.slice(0, most - room), ...busy].map((q) => q.name))];
  // With nothing in it that every object has: a queue may be called "constructor".
  const lately: Record<string, Lately> = Object.create(null);
  // One that went away in the meantime is left out.
  const next = async (): Promise<void> => {
    const name = rest.shift();
    if (!name) return;
    await callQuiet<{ points: QueuePoint[] }>(`${queueAt(host, name)}/rates?seconds=300`).then((r) => void (lately[name] = r.points), () => {});
    return next();
  };
  await Promise.all(Array.from({ length: 4 }, next));
  return { list, lately };
}
export const queuesPath = (host: string) => `${at(host)}/queues?lately`;
/** Asking a host that sleeps for its queues wakes it, so that's only done when somebody presses for it. */
export const useQueues = (host: Its, awake: boolean) => useKnown<Queues>(queuesPath(refOf(host)), { every: 15_000, still: !awake, read: () => queues(host) });
/** One queue: who reads it, and what's routed to it. */
export type Whole = QueueDetail & {
  stored_bytes?: number;
  effective?: { message_ttl: number | null; expires: number | null; max_length: number | null; max_length_bytes: number | null; overflow: string; dead_letter_routing_key: string | null; max_priority: number | null; single_active_consumer: boolean; delivery_limit: number | null };
};
export const useQueue = (host: string, queue: string) => useKnown<Whole>(queueAt(host, queue), { every: 5000 });
export const useLately = (host: string, queue: string) => useKnown<Lately>(`${queueAt(host, queue)}/rates`, { every: 5000, read: () => callQuiet<{ points: QueuePoint[] }>(`${queueAt(host, queue)}/rates?seconds=300`).then((r) => r.points) });
/** The server also says which rule fits it. */
export type Exchange = Kept & { policy?: string | null };
export const exchangesPath = (host: string) => `${at(host)}/exchanges`;
export const useExchanges = (host: string, awake: boolean) => useKnown<Exchange[]>(exchangesPath(host), { every: 15_000, still: !awake });
export const useBindings = (host: string, awake: boolean) => useKnown<Binding[]>(`${at(host)}/bindings`, { every: 30_000, still: !awake });

/** What a host has of its own. An older server only has it in one list with every other host's. */
type Of = "connections" | "channels" | "policies";
const listPath = (host: Its, what: Of) => `${at(refOf(host))}/${what}`;
const listOf = <T extends { vhost: string }>(host: Its, what: Of) =>
  host.ref === undefined ? callQuiet<T[]>(`${all}/${what}`).then((l) => l.filter((v) => v.vhost === host.name)) : callQuiet<T[]>(listPath(host, what));
/** Who a client is and where it comes from is only said to somebody who may open messages. `user` is null for a login of several hosts. */
export type Client = Omit<Connection, "name" | "user" | "peer" | "client"> & Partial<Pick<Connection, "name" | "peer" | "client">> & { user?: string | null; connection_name?: string | null };
export const connectionsPath = (host: Its) => listPath(host, "connections");
export const useConnections = (host: Its) => useKnown<Client[]>(connectionsPath(host), { every: 10_000, read: () => listOf(host, "connections") });
/** Ends one. Where it's a server's own list, by the server's own route. */
export const connectionAt = (host: Its, id: number) => `${host.ref === undefined ? all : at(refOf(host))}/connections/${id}`;
export const useChannels = (host: Its) => useKnown<Channel[]>(listPath(host, "channels"), { every: 10_000, read: () => listOf(host, "channels") });
export const rulesPath = (host: Its) => listPath(host, "policies");
const rulesOf = (host: Its) => listOf<Policy>(host, "policies");
export const useRules = (host: Its) => useKnown<Policy[]>(rulesPath(host), { every: 30_000, read: () => rulesOf(host) });

export type Rights = Omit<Permission, "vhost">;
/** A login, and what it may do on this host. */
export type Login = Rights & {
  name: string;
  /** roll secrets made it for an app that's linked, and changes its password itself. */
  link: boolean;
  /** The server counts it as this host's alone, and ends it with what it made. An older one doesn't say. */
  own?: boolean;
  /** It's also there for other hosts. Only whoever runs this roll sees or changes one of those. */
  elsewhere?: boolean;
  /** What it may do on the server itself. Not said to anybody else. */
  tags?: string[];
  /** Who last got its password from roll, a person or `token:…`, and when. */
  made_by?: string | null;
  made_ms?: number | null;
  /** It's from before the host was given to this project. A new password makes it this project's own. */
  before?: boolean;
  /** It can use no host yet. */
  stray?: boolean;
};
type Own = { logins: Login[]; more: number };
export type Logins = { list: readonly Login[]; /** How many others can use it that aren't this host's alone, where they aren't in the list. */ more: number };
export const loginsPath = (host: Its) => `${at(refOf(host))}/logins`;
const usersPath = `${all}/users`;
export const bySecrets = (name: string) => /^roll-[a-z0-9]{12}$/.test(name);
/** Everybody's logins, narrowed to those of one host, with what the host's own list says of them. */
export const loginsOf = (users: readonly User[], name: string, own?: Own): Logins => ({
  list: users.flatMap((u) => {
    const p = u.permissions.find((p) => p.vhost === name);
    const its = own?.logins.find((l) => l.name === u.name);
    return p ? [{ ...its, own: !!its, configure: p.configure, write: p.write, read: p.read, name: u.name, link: bySecrets(u.name), elsewhere: u.permissions.length > 1, tags: u.tags }] : [];
  }),
  more: 0,
});
async function logins(host: Its): Promise<Logins> {
  const [own, users] = await Promise.all([host.ref === undefined ? undefined : callQuiet<Own>(loginsPath(host)), operators<User[]>(usersPath)]);
  if (users) return loginsOf(users, host.name, own);
  // An older server only answers whoever runs it.
  if (!own) throw new ApiError("Only the people who run this roll see its logins", 403);
  return { list: own.logins.map((l) => ({ ...l, own: true })), more: own.more };
}
export const useLogins = (host: Its) => useKnown<Logins>(loginsPath(host), { every: 30_000, read: () => logins(host) });
/** What a login made ends with its old password, where the server names its hosts by `ref`. */
export const endsLogins = (host: Its) => host.ref !== undefined;
/** Whether the server counts `to` as less than `was`: patterns can't be compared, so any change does but to everything. */
export const less = (was: Rights, to: Rights) => (["configure", "write", "read"] as const).some((k) => was[k] !== to[k] && to[k] !== ".*");
/** A new password: the one somebody `chose`, which only whoever runs this roll can, or one that's made here or by the server. */
export async function renewLogin(host: Its, { name, tags, own }: Login, disconnect: boolean, password: string, chose = false): Promise<Omit<VHostCredentials, "urls"> & Partial<Pick<VHostCredentials, "urls">>> {
  const cut = disconnect && { disconnect };
  if (tags && (chose || !(own && endsLogins(host)))) return { user: name, password, ...(await call<{ disconnected?: boolean }>("PUT", `${usersPath}/${encodeURIComponent(name)}`, { password, ...cut })) };
  return call<VHostCredentials>("POST", `${at(refOf(host))}/credentials`, { user: name, ...cut });
}
export const loginAt = (host: Its, name: string) => `${loginsPath(host)}/${encodeURIComponent(name)}`;
/** Deletes one that was made just now, for this host alone. */
export async function dropLogin(host: Its, name: string) {
  await call("DELETE", host.ref !== undefined ? loginAt(host, name) : `${usersPath}/${encodeURIComponent(name)}`);
  showLogin(host, name);
}
/** Shows a change to one before the list is read again; without `next` it's gone. */
export const showLogin = (host: Its, name: string, next?: Login) =>
  setKnown<Logins>(loginsPath(host), (was) => ({ ...was, list: next ? (was.list.some((l) => l.name === name) ? was.list.map((l) => (l.name === name ? next : l)) : [...was.list, next]) : was.list.filter((l) => l.name !== name) }));
/**
 * Makes a login. The server gives one that's there already a new password, which cuts off whoever uses it: so
 * all of them are read right before, on any host or none, by whoever may, and `only_new` has the server
 * refuse one that somebody made in between, or that this person isn't told of.
 */
export async function newLogin(host: Its, name: string): Promise<VHostCredentials> {
  // A server from before hosts had a `ref` doesn't know `only_new` either: nobody there would refuse it, so it's asked again after a no.
  const known = (await operators<User[]>(usersPath)) ?? (host.ref === undefined ? await callQuiet<User[]>(usersPath).catch(() => null) : null);
  if (!known && host.ref === undefined) throw new ApiError(`It can't be told whether there's a login called ${name} already. Try again.`, 409);
  const was = known?.find((u) => u.name === name);
  if (was) throw new ApiError(`There's a login called ${name} already${was.permissions.some((p) => p.vhost === host.name) ? ". Its password can be changed in Settings." : was.permissions.length ? ", on another host. Let that one in here from Settings, or choose another name." : ", which can't use any host. Settings has it."}`, 409);
  const made = await call<VHostCredentials>("POST", `${at(refOf(host))}/credentials`, { user: name, only_new: true }).catch((e) => {
    throw e instanceof ApiError && e.status === 409 ? new ApiError(`There's a login called ${name} already. Choose another name.`, 409) : e;
  });
  showLogin(host, made.user, { name: made.user, configure: ".*", write: ".*", read: ".*", link: false, own: host.ref !== undefined, tags: host.ref === undefined ? ["management"] : undefined });
  return made;
}
/** Saves a rule. A new one never takes the place of one with its name, however long ago the list was read. */
export async function saveRule(host: Its, name: string, rule: Pick<Policy, "pattern" | "apply_to" | "definition" | "priority">, isNew: boolean): Promise<Policy> {
  if (isNew && (await rulesOf(host)).some((p) => p.name === name && !p.operator)) throw new ApiError(`There's a rule called ${name} already. Choose another name, or change that one.`, 409);
  const made = await call<Policy>("PUT", `${all}/policies/${encodeURIComponent(refOf(host))}/${encodeURIComponent(name)}`, { ...rule, ...(isNew && { only_new: true }) });
  setKnown<Policy[]>(rulesPath(host), (l) => [...l.filter((p) => p.operator || p.name !== name), made]);
  return made;
}

/** Logins that can use no host: they're on nobody's list, and still count on the server. */
export const othersPath = (host: Its) => `${usersPath}?not=${encodeURIComponent(host.name)}`;
export const othersOf = (users: readonly User[], name: string) => users.filter((u) => !u.permissions.some((p) => p.vhost === name));
export const useOthers = (host: Its, asks: boolean) => useKnown<User[]>(asks ? othersPath(host) : null, { every: 60_000, read: () => operators<User[]>(usersPath).then((l) => othersOf(l ?? [], host.name)) });

/** What went through a host a second, and what waited to be worked on, when it was asked (unix seconds). */
type Flow = { t: number; in: number; out: number };
type Held = { t: number; waiting: number };
/** What this page has heard of its hosts in the last minutes, for a server that doesn't keep a host's own. */
const recent = new Map<string, { same: () => boolean; flow: Flow[]; held: Held[] }>();
const minutes = 300;
const step = 5;
function remember(host: string, now: { flow?: Flow; held?: Held }) {
  const was = recent.get(host);
  const it = was?.same() ? was : { same: sameEyes(), flow: [], held: [] };
  recent.set(host, it);
  const late = <T extends { t: number }>(all: T[], next?: T) => (next ? [...all.filter((p) => p.t > next.t - minutes - 60), next] : all);
  it.flow = late(it.flow, now.flow);
  it.held = late(it.held, now.held);
}
export type Moment = { t: number; in: number | null; out: number | null; waiting: number | null };
/** Five minutes up to `now`, a step of 5 seconds each. What was last said counts for 15 seconds, and after that it isn't known. */
export function fiveMinutes(flow: readonly Flow[], held: readonly Held[], now: number): Moment[] {
  const end = Math.ceil(now / step) * step;
  return Array.from({ length: minutes / step }, (_, i) => {
    const t = end - minutes + (i + 1) * step;
    const by = <T extends { t: number }>(all: readonly T[]) => all.findLast((p) => p.t <= t && p.t > t - 3 * step);
    const f = by(flow);
    return { t, in: f?.in ?? null, out: f?.out ?? null, waiting: by(held)?.waiting ?? null };
  });
}
type Kept5 = { points: { t: number; publish: number; deliver: number; waiting?: number }[] };
/** From the first moment something is known of: a page that was just opened isn't drawn with minutes it never heard. */
export function heardOf(points: Moment[]): Moment[] {
  const first = points.findIndex((p) => p.in !== null || p.out !== null || p.waiting !== null);
  return first < 0 ? [] : points.slice(first);
}
/** A host's last five minutes, asked every 5 seconds: the server's own, or what this page has heard since it was opened. */
export function useFiveMinutes(host: string, awake: boolean): { points: Moment[]; /** Since when, where that's less. */ since?: number } | null {
  const path = `${at(host)}/rates?seconds=${minutes}`;
  const [none, not] = useState(false);
  const own = useKnown<Kept5 | null>(path, { every: none ? 0 : step * 1000, read: () => callQuiet<Kept5>(path).catch(missing) });
  const off = own.value === null;
  useEffect(() => not(off), [off]);
  const flow = useKnown<VHost>(off ? at(host) : null, { every: step * 1000, read: () => hosted(host) });
  // Its queues are only asked for while it's awake: that would wake it.
  const list = useKnown<number>(off && awake ? `${at(host)}/queues?waiting` : null, {
    every: step * 1000,
    read: async () => {
      const { waiting } = waitingIn(await callQuiet<Queue[]>(`${at(host)}/queues`));
      remember(host, { held: { t: Date.now() / 1000, waiting } });
      return waiting;
    },
  });
  const now = Math.max(own.at, flow.at, list.at) / 1000;
  return useMemo(() => {
    if (own.value) {
      const all = own.value.points;
      return { points: fiveMinutes(all.map((p) => ({ t: p.t, in: p.publish, out: p.deliver })), all.flatMap((p) => (p.waiting === undefined ? [] : [{ t: p.t, waiting: p.waiting }])), now) };
    }
    if (!off) return null;
    const it = recent.get(host);
    const first = Math.min(it?.flow[0]?.t ?? now, it?.held[0]?.t ?? now);
    return { points: heardOf(fiveMinutes(it?.flow ?? [], it?.held ?? [], now)), since: now - first < minutes - 2 * step ? first : undefined };
  }, [own.value, off, host, now]);
}

const DAY = 86_400;
export type Used = Pick<Usage, "daily" | "pricing">;
const usedPath = (name: string) => `${all}/usage?vhost=${encodeURIComponent(name)}&days=400`;
/** Each day it was charged for, as far back as the server keeps them. It wakes nothing. `null` where only whoever runs this roll is told. */
export const useUsed = (host: Its) => useKnown<Used | null>(usedPath(host.name), { every: 60_000, read: () => operators<Used>(usedPath(host.name)) });
export const ranges = ["7d", "30d", "90d"] as const;
const spans = { "7d": SPAN["7d"], "30d": SPAN["30d"], "90d": 90 * DAY };
export type Range = (typeof ranges)[number];
/** The same names as its numbers will have, a step a day. */
export function daysOf({ daily }: Pick<Used, "daily">, range: Range, now: number, host?: Pick<VHost, "connections" | "stored_bytes">): Series {
  const from = Math.floor(now / DAY) * DAY - spans[range] + DAY;
  const steps = Array.from({ length: spans[range] / DAY }, (_, i) => from + i * DAY);
  const of = new Map(daily.map((d) => [d.day, d]));
  const first = daily[0]?.day ?? Infinity;
  const each = (get: (d: Usage["daily"][number]) => number) => steps.map((s) => (s < first || now - s < 60 ? null : of.has(s) ? get(of.get(s)!) : 0));
  // Today isn't over: an hour of it is an hour of what there was of it.
  const connections = each((d) => d.connection_hours).map((v, i) => v && v / (Math.min(DAY, now - steps[i]) / 3600));
  const series = { messages_in: each((d) => d.published), messages_out: each((d) => d.delivered), connections, stored_bytes: steps.map((s) => of.get(s)?.stored_bytes ?? null) };
  // Two apps for a minute are none of a day: as in its numbers, the last step is what there is now.
  if (host && now - steps.at(-1)! >= 60) {
    series.connections[steps.length - 1] = host.connections;
    series.stored_bytes[steps.length - 1] = host.stored_bytes;
  }
  // Its `range` is one of those a server's numbers have. Nothing that draws days reads it.
  return { range: range === "90d" ? "30d" : range, step_s: DAY, from, to: from + spans[range], awake: steps.map((s) => (s < first ? null : 1)), series, totals: {} };
}
/** A month's bill from what each of its days cost. */
export function billOf({ daily, pricing }: Used, month: string, now: number): Bill {
  const start = Date.parse(month + "-01T00:00:00Z") / 1000;
  const next = new Date(start * 1000);
  next.setUTCMonth(next.getUTCMonth() + 1);
  const end = next.getTime() / 1000;
  const rows = daily.filter((d) => d.day >= start && d.day < end);
  const sum = (get: (d: Usage["daily"][number]) => number) => rows.reduce((n, d) => n + get(d), 0);
  const messages = (sum((d) => d.published + d.delivered) / 1e6) * pricing.usd_per_million_messages;
  const connections = sum((d) => d.connection_hours) * pricing.usd_per_connection_hour;
  // The server rounds a day to a hundredth of a cent.
  const total_usd = Math.max(
    sum((d) => d.usd),
    messages + connections,
  );
  const of = new Map(rows.map((d) => [d.day, d.usd]));
  const days = Array.from({ length: Math.ceil((Math.min(end, now) - start) / DAY) }, (_, i) => ({ day: new Date((start + i * DAY) * 1000).toISOString().slice(0, 10), usd: of.get(start + i * DAY) ?? 0 }));
  // From its first day on: a host that was made on the 20th didn't cost nothing before that.
  const since = now - Math.max(start, daily[0]?.day ?? now);
  return {
    month,
    metered: true,
    total_usd,
    projected_usd: now < end && since >= DAY ? total_usd + (total_usd / since) * (end - now) : null,
    days,
    parts: [
      { key: "messages", usd: messages },
      { key: "connections", usd: connections },
      { key: "stored", usd: Math.max(0, total_usd - messages - connections) },
    ],
  };
}

/** Only the server's own records: the list of hosts and what was charged. Neither wakes a host nor opens a message. */
export const hostAhead = (host: string) => {
  ahead(at(host), () => hosted(host));
  // By its name, which a card that goes by an id doesn't say.
  if (!/^vh_[0-9a-f]{20}$/.test(host)) ahead(usedPath(host), () => operators<Used>(usedPath(host)));
};

export type Open = {
  /** What its paths name it by. Its name is `host.name`. */
  id: string;
  host: Host;
  heard: Heard<Host>;
  queues: Heard<Queues>;
  /** It's running, or somebody here asked for what's in it. */
  awake: boolean;
  wake: () => void;
};
export const OpenHost = createContext<Open | null>(null);
export function useOpenHost() {
  const h = useContext(OpenHost);
  if (!h) throw new Error("useOpenHost is for the page of a queue host");
  return h;
}
