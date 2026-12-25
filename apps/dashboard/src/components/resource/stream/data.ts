import { createContext, useContext } from "react";
import { ahead, setKnown, useKnown, type Heard } from "@/lib/known";
import { numbersQuery } from "@/lib/numbers-api";
import { ApiError, callQuiet, streams, type PartitionStats, type StreamDetail, type StreamGroup, type StreamUsage, type TopicDetail } from "@/lib/roll-api";
import { SPAN, type Bill, type Series, type Window } from "../numbers";
import type { NotMetered } from "@/lib/numbers-api";
import { standing } from "./words";

/** The routes are crates/stream-broker/src/http. Nothing here asks for a message: only `messages.tsx` does, when somebody presses for it. */
export type Settings = { auto_create_topics: boolean; default_partitions: number; max_partitions: number; ingress_bytes_per_s: number; egress_bytes_per_s: number; /** Null is the server's own, seven days; -1 is forever. */ retention_ms: number | null };
export type Stream = StreamDetail & { settings: Settings; security_protocol: string; branch_of: { stream: string; created_at: number } | null };
export type Topic = Omit<TopicDetail, "partition_stats"> & { partition_stats: (PartitionStats & { error?: string })[]; effective_configs: Record<string, { value: string; default: boolean }> };

export const at = (id: string) => `/v1/streams/${encodeURIComponent(id)}`;
/** Deletes a key, and takes it off the list that's shown. */
export async function dropKey(id: string, username: string) {
  await streams.deleteKey(id, username);
  setKnown<Stream>(at(id), (s) => ({ ...s, keys: s.keys.filter((k) => k.username !== username) }));
}
export const topicAt = (id: string, topic: string) => `${at(id)}/topics/${encodeURIComponent(topic)}`;
export const groupAt = (id: string, group: string) => `${at(id)}/groups/${encodeURIComponent(group)}`;

type Offset = { topic: string; partition: number; committed_offset: number; high_watermark: number | null; lag: number | null; committed_at?: number };
type GroupAnswer = {
  group_id: string;
  group: { state: string; members: { member_id: string; /** Who it is and where it connects from: only for somebody who may open messages. */ client_id?: string; client_host?: string; assigned: [string, number[]][] }[] } | null;
  /** Not said right after it was moved: nobody reads for it then. */
  http_consumers?: { consumer: string; partitions: { topic: string; partition: number }[] }[];
  offsets: Offset[];
  lag: number;
};
/** One partition of a topic, as a group has read it. */
export type Part = { partition: number; read: number; end: number | null; lag: number; /** When it last said how far it is (unix seconds). */ last?: number };
/** Whoever reads for a group: a connection, or a consumer over HTTP. */
export type Reader = { id: string; name: string; from?: string; holds: readonly (readonly [string, readonly number[]])[] };
export type Group = { id: string; state: string; lag: number; on: readonly { topic: string; lag: number; last?: number; parts: readonly Part[] }[]; readers: readonly Reader[] };

export function groupOf(a: GroupAnswer): Group {
  const by = new Map<string, Part[]>();
  for (const o of a.offsets) by.set(o.topic, [...(by.get(o.topic) ?? []), { partition: o.partition, read: o.committed_offset, end: o.high_watermark, lag: o.lag ?? 0, last: o.committed_at }]);
  const newest = (parts: readonly Part[]) => Math.max(0, ...parts.map((p) => p.last ?? 0)) || undefined;
  return {
    id: a.group_id,
    state: a.group?.state ?? "Stable",
    lag: a.lag,
    on: [...by].map(([topic, parts]) => ({ topic, parts: parts.sort((x, y) => x.partition - y.partition), lag: parts.reduce((n, p) => n + p.lag, 0), last: newest(parts) })).sort((x, y) => y.lag - x.lag || x.topic.localeCompare(y.topic)),
    readers: [
      ...(a.group?.members ?? []).map((m, i): Reader => ({ id: m.member_id, name: m.client_id === undefined ? `Reader ${i + 1}` : m.client_id || m.member_id, from: m.client_host?.replace(/^\//, ""), holds: m.assigned })),
      ...(a.http_consumers ?? []).map((c): Reader => {
        const holds = new Map<string, number[]>();
        for (const p of c.partitions) holds.set(p.topic, [...(holds.get(p.topic) ?? []), p.partition]);
        return { id: c.consumer, name: c.consumer, from: "HTTP", holds: [...holds] };
      }),
    ],
  };
}

export const useStream = (id: string) => useKnown<Stream>(at(id), { every: 15_000, read: () => callQuiet<Stream>(at(id)) });
export const useTopic = (id: string, topic: string | null) => useKnown<Topic>(topic && topicAt(id, topic), { every: 10_000, read: () => callQuiet<Topic>(topicAt(id, topic!)) });
export const useGroup = (id: string, group: string) => useKnown<Group>(groupAt(id, group), { every: 5000, read: () => callQuiet<GroupAnswer>(groupAt(id, group)).then(groupOf) });

/** Groups that are read whole each time: those that are furthest behind come first. The rest say how far behind they are, and open. */
export const most = 24;
/** Topics the overview has room for. */
export const room = 5;
export type Groups = { list: readonly StreamGroup[]; whole: Readonly<Record<string, Group>> };
/** `short`: only those that have something left to read, for whoever only wants to know whether one is stuck. */
export async function groups(id: string, short = false): Promise<Groups> {
  const list = (await callQuiet<StreamGroup[]>(`${at(id)}/groups`)).sort((a, b) => b.lag - a.lag || a.group_id.localeCompare(b.group_id));
  // With nothing in it that every object has: an app may call its group "constructor".
  const whole: Record<string, Group> = Object.create(null);
  const rest = list.slice(0, most).flatMap((g) => (short && !g.lag ? [] : g.group_id));
  // One that went away in the meantime is left out.
  const next = async (): Promise<void> => {
    const g = rest.shift();
    if (!g) return;
    await callQuiet<GroupAnswer>(groupAt(id, g)).then((a) => void (whole[g] = groupOf(a)), () => {});
    return next();
  };
  await Promise.all(Array.from({ length: 4 }, next));
  return { list, whole };
}
export const useGroups = (id: string) => useKnown<Groups>(`${at(id)}/groups?whole`, { every: 15_000, read: () => groups(id) });
/** The groups that need somebody, the furthest behind first. */
/** The most any group has left to read, as its numbers count it. One nobody has used for days isn't behind, it's left over. */
export function furthest(all: Groups | undefined, now = Date.now()): number | undefined {
  const used = (all?.list ?? []).filter((g) => !all!.whole[g.group_id] || standing(all!.whole[g.group_id], now).says !== "Not in use");
  return used.length ? Math.max(...used.map((g) => g.lag)) : undefined;
}
export const inTrouble = (all: Groups | undefined, now = Date.now()) => (all?.list ?? []).flatMap((g) => (all?.whole[g.group_id] && standing(all.whole[g.group_id], now).bad ? [all.whole[g.group_id]] : []));

/** Only what neither wakes it nor opens a message: its settings and topics, and what went through it. */
export const streamAhead = (id: string) => {
  ahead(at(id), () => callQuiet<Stream>(at(id)));
  ahead(usagePath(id, "24h"), () => usage(id, "24h"));
};

/** A route a server doesn't have yet is a 404, and to a token "unmatched", a 403. What's read instead says itself who may. */
export const missing = (e: unknown) => {
  if (e instanceof ApiError && (e.status === 404 || e.status === 403)) return null;
  throw e;
};
/** What a server that keeps numbers answers, else null: this kind has no `/numbers` yet, and its page knows it's there. */
export const useMinutes = (path: string | null, { range, to }: Window) =>
  useKnown<Series | null>(path && `${path}/numbers${numbersQuery(range, to)}`, { every: to ? 0 : 60_000, read: () => callQuiet<Series>(`${path}/numbers${numbersQuery(range, to)}`).catch(missing) });
/** Its lists are read more often than its numbers, and both say how it is now: the line ends at what the list says, so a page never has two answers. */
export function endingAt(s: Series, now: Readonly<Record<string, number | undefined>>): Series {
  const has = Object.entries(now).filter(([key, v]) => v !== undefined && s.series[key]?.length);
  return has.length ? { ...s, series: { ...s.series, ...Object.fromEntries(has.map(([key, v]) => [key, [...s.series[key]!.slice(0, -1), v!]])) } } : s;
}
export const useBill = (path: string, month?: string) =>
  useKnown<Bill | NotMetered | null>(`${path}/spend${month ? `?month=${month}` : ""}`, { every: 300_000, read: () => callQuiet<Bill | NotMetered>(`${path}/spend${month ? `?month=${month}` : ""}`).catch(missing) });

type Row = { hour: number; bytes_in: number; bytes_out: number; records_in: number };
type Usage = StreamUsage & { usage: Row[]; storage: { at: number; local_bytes: number; remote_bytes: number }[]; remote?: { remote_bytes: number } };
export type Hours = { series: Series; month: StreamUsage["estimate"]["monthly_usd"] };
const usagePath = (id: string, range: Range) => `${at(id)}/usage?hours=${SPAN[range] / 3600}`;
export const ranges = ["24h", "7d", "30d"] as const;
export type Range = (typeof ranges)[number];
const hour = 3600;
/** What a stream was charged by, hour by hour: the same names as its numbers will have. */
export function hoursOf(u: Pick<Usage, "usage" | "storage" | "remote">, range: Range, now: number): Series {
  const step = range === "30d" ? 4 * hour : hour;
  const to = Math.floor(now / step) * step + step;
  const from = to - SPAN[range];
  const steps = Array.from({ length: SPAN[range] / step }, (_, i) => from + i * step);
  const sum = new Map<number, Row>();
  for (const r of u.usage) {
    const key = Math.floor(r.hour / step) * step;
    const was = sum.get(key);
    sum.set(key, { hour: key, bytes_in: r.bytes_in + (was?.bytes_in ?? 0), bytes_out: r.bytes_out + (was?.bytes_out ?? 0), records_in: r.records_in + (was?.records_in ?? 0) });
  }
  // The last step isn't over: a second of it is a second of what there was of it.
  const each = (key: "bytes_in" | "bytes_out" | "records_in") => steps.map((s) => (now - s < 60 ? null : (sum.get(s)?.[key] ?? 0) / Math.min(step, now - s)));
  // What's on a disk here is in object storage too, but for the newest.
  const held = new Map(u.storage.map((s) => [Math.floor(s.at / step) * step, Math.max(s.local_bytes, s.remote_bytes)]));
  // It's measured every five minutes: until the first time, what it stores now.
  const newest = steps.at(-1)!;
  if (!held.has(newest) && u.remote?.remote_bytes) held.set(newest, u.remote.remote_bytes);
  const series = { messages_in: each("records_in"), bytes_in: each("bytes_in"), bytes_out: each("bytes_out"), stored_bytes: steps.map((s) => held.get(s) ?? null) };
  return { range, step_s: step, from, to, awake: steps.map(() => 1), series, totals: {} };
}
/** Before it was made there's nothing, not none. */
export function sinceMade(s: Series, made: number): Series {
  const first = Math.floor((made - s.from) / s.step_s);
  if (first <= 0) return s;
  const blank = <T,>(l: readonly T[]) => l.map((v, i) => (i < first ? null : v));
  return { ...s, awake: blank(s.awake), series: Object.fromEntries(Object.entries(s.series).map(([key, l]) => [key, blank(l!)])) };
}
/** What a stream stores that nobody ever wrote to: none, in every step it ran. */
export const storesNone = (s: Series): Series => ({ ...s, series: { ...s.series, stored_bytes: s.awake.map((a) => (a ? 0 : null)) } });
const usage = (id: string, range: Range): Promise<Hours> => callQuiet<Usage>(usagePath(id, range)).then((u) => ({ series: hoursOf(u, range, Date.now() / 1000), month: u.estimate.monthly_usd }));
export const useHours = (id: string, range: Range | null): Heard<Hours> => useKnown<Hours>(range && usagePath(id, range), { every: 60_000, read: () => usage(id, range!) });

export type Open = { id: string; stream: Stream; heard: Heard<Stream>; groups: Heard<Groups> };
export const OpenStream = createContext<Open | null>(null);
export function useOpenStream() {
  const s = useContext(OpenStream);
  if (!s) throw new Error("useOpenStream is for the page of a stream");
  return s;
}
