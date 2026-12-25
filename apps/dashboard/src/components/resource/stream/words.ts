import { formatCount } from "@/lib/format-count";
import { formatBytes, type StreamKey } from "@/lib/roll-api";
import type { Group, Part } from "./data";

export { lasted, since } from "../tasks/words";
export { dated, when, whenExactly } from "../mcp_upstream/words";
export { listed };
import { dated, when } from "../mcp_upstream/words";
import { listed, whyOf as said } from "../repo/words";
import { since } from "../tasks/words";

/** It follows a sentence of ours, and some of the server's start small. */
export const whyOf = (e: unknown) => said(e).replace(/^[a-z]+(?= )/, (w) => w.charAt(0).toUpperCase() + w.slice(1));
export const many = (n: number, one: string, more = one + "s") => `${formatCount(n)} ${n === 1 ? one : more}`;

/** Longer than this without a word from whoever reads, and it isn't reading. */
const quiet = 5 * 60;
/** A group nobody has used for this long isn't missed. */
const unused = 3 * 86_400;
export type Standing = {
  /** In a list: "43.5k behind", "Reading, 221 left". */
  says: string;
  /** What's wrong, or how it stands, as a sentence without its end. */
  why: string;
  /** Only where somebody has to do something: there's something to read and nobody reads it. Behind and reading is only busy. */
  bad?: boolean;
  /** Since when nobody does, as the server says it: "since 21:33". */
  since?: string;
};
/** How a group stands, from how far it is and when it last said so. */
export function standing(g: Group, now = Date.now()): Standing {
  const { lag, readers } = g;
  const last = Math.max(0, ...g.on.map((t) => t.last ?? 0));
  const ago = last ? now / 1000 - last : 0;
  const behind = `${formatCount(lag)} behind`;
  if (!readers.length) {
    if (!lag) return { says: "Caught up", why: "Nobody is connected, and there's nothing to read" };
    if (last && ago > unused) return { says: "Not in use", why: `Nobody has read with it since ${dated(last * 1000)}` };
    // An app that starts again is gone for a moment.
    if (last && ago < quiet) return { says: behind, why: `Nobody is connected right now. It last read ${since(last * 1000, now)}` };
    return { says: behind, why: last ? `Nobody is connected. It last read ${since(last * 1000, now)}` : "Nobody is connected", bad: true, since: last ? `since ${when(last * 1000, now)}` : undefined };
  }
  if (!lag) return { says: "Caught up", why: "It has read everything" };
  const stuck = stuckOf(g, now);
  if (!stuck.length) return { says: `Reading, ${formatCount(lag)} left`, why: `It's reading, with ${many(lag, "message")} left` };
  const all = stuck.reduce((n, s) => n + s.partitions.length, 0);
  const from = `since ${when(Math.max(...stuck.map((s) => s.last)) * 1000, now)}`;
  return { says: behind, why: `${all === 1 ? `Partition ${stuck[0].partitions[0]} hasn't` : `${all} partitions haven't`} been read ${from}`, bad: true, since: from };
}
/**
 * The partitions somebody holds and doesn't read. A message that came a moment ago says nothing, so it takes
 * a hundred of them; `behind_since` would say it for fewer (the server doesn't have that yet).
 */
export function stuckOf(g: Group, now = Date.now()) {
  return g.on.flatMap((t) => {
    const parts = t.parts.filter((p) => p.lag >= 100 && p.last && now / 1000 - p.last > quiet);
    return parts.length ? [{ topic: t.topic, partitions: parts.map((p) => p.partition), last: Math.max(...parts.map((p) => p.last!)) }] : [];
  });
}

export const day = 86_400_000;
/** "7 days", "36 hours", "forever". */
const spans = [[day, "day"], [3_600_000, "hour"], [60_000, "minute"], [1000, "second"]] as const;
export function keptFor(ms: number) {
  if (ms < 0) return "forever";
  const [size, unit] = spans.find(([s]) => ms >= s && ms % s === 0) ?? spans.find(([s]) => ms >= s) ?? spans.at(-1)!;
  const n = Math.round((ms / size) * 100) / 100;
  return `${n.toLocaleString("en-US")} ${n === 1 ? unit : `${unit}s`}`;
}

/**
 * What a topic that kept the newest of each key loses when it keeps everything for a while instead: its
 * limits, which didn't count until then, do. Nothing: it has none, or they count already.
 */
export function goesByTime({ policy, keeps, most }: { policy: string; keeps: number; most: number }): string | undefined {
  if (policy.includes("delete") || (keeps < 0 && most < 0)) return;
  const old = keeps >= 0 && `Keys that weren't written in the last ${keptFor(keeps).replace(/^1 /, "")} are deleted`;
  const size = most >= 0 && `the oldest are deleted where a partition holds more than ${formatBytes(most)}`;
  const both = old && size ? `${old}, and ${size}` : old || upper(size as string);
  return `${both}. They can't be brought back. Forever deletes nothing.`;
}
const upper = (s: string) => s.charAt(0).toUpperCase() + s.slice(1);

export type Goal = { to: "earliest" } | { to: "latest" } | { to: "time"; ms: number };
type Ends = readonly { partition: number; log_start_offset: number; high_watermark: number; max_timestamp: number; error?: string }[];
/** What moving a group means, partition by partition: some can go on while others go back. */
export type Moves = { skips: number; again: number; /** Partitions where it isn't known how many, by the way they go. */ on: number; back: number; either: number };
/** From where each stood to where it stands. What's gone already is neither skipped nor read again. */
export function movesTo(parts: readonly Part[], to: (p: Part) => number | "on" | "back" | "either", ends: Ends = []): Moves {
  const all: Moves = { skips: 0, again: 0, on: 0, back: 0, either: 0 };
  for (const p of parts) {
    const at = to(p);
    if (typeof at !== "number") all[at]++;
    else {
      const from = Math.max(p.read, ends.find((e) => e.partition === p.partition)?.log_start_offset ?? 0);
      if (at > from) all.skips += at - from;
      else all.again += from - at;
    }
  }
  return all;
}
/**
 * Where a group will stand, as far as it can be told without opening a message: the two ends are known, and
 * so is a time after the newest. Whatever it had read by its last word came before that.
 */
export function movesBy(goal: Goal, parts: readonly Part[], ends: Ends | undefined): Moves {
  return movesTo(
    parts,
    (p) => {
      const e = ends?.find((e) => e.partition === p.partition && !e.error);
      if (goal.to === "earliest") return e ? e.log_start_offset : "back";
      const end = e?.high_watermark ?? p.end;
      if (goal.to === "latest") return end ?? "on";
      if (end !== null && e && goal.ms > e.max_timestamp) return end;
      if (end !== null && p.read >= end) return "back";
      return p.last && goal.ms > (p.last + 1) * 1000 ? "on" : "either";
    },
    ends,
  );
}
/** `upTo`: only the newest of each key is there, so between two places are fewer messages than numbers. */
export function saysMoves({ skips, again, on, back, either }: Moves, goal: Goal | null, upTo = false): string {
  const n = (count: number) => `${upTo ? "up to " : ""}${count.toLocaleString("en-US")} ${count === 1 ? "message" : "messages"}`;
  const never = (count: number) => `nobody in this group will read ${count === 1 ? "it" : "them"}`;
  if (!on && !back && !either) {
    if (!skips && !again) return "It's there already, so nothing is skipped or read again.";
    return [skips && `Skips ${n(skips)}, ${never(skips)}.`, again && `Reads ${n(again)} again.`].filter(Boolean).join(" ");
  }
  if (goal?.to === "earliest") return "Reads everything that's still there again.";
  if (goal?.to === "latest") return "Skips what it hasn't read, nobody in this group will read that.";
  if (either || ((on || skips) && (back || again))) return "Where it has read past that time, it reads messages again. Where it hasn't got that far, it skips what's in between, and nobody in this group will read that. How many is said once it's moved, and you can put it back then.";
  if (on || skips) return "Skips what it hasn't read from before that time, nobody in this group will read that. How many is said once it's moved, and you can put it back then.";
  return "Reads what came since that time again.";
}

/** The keys that came along when the stream was given to this project, whose old people may still have them. */
export function cameAlong(keys: readonly StreamKey[]) {
  const came = keys.filter((k) => k.before);
  if (!came.length) return undefined;
  const one = came.length === 1;
  return {
    one,
    says: `${one ? `The key ${came[0].label || came[0].username} is` : `${many(came.length, "key")} are`} from before this stream was moved to this project. Whoever has ${one ? "it" : "them"} still gets in.`,
    todo: one ? "Make a new one for your own apps, then revoke it." : "Make new ones for your own apps, then revoke them.",
  };
}

/** What goes on opening something once it's protected. What was handed out before goes on working: a stream's key, a queue host's login. */
export type Opens = {
  goes: readonly { name: string; /** The route that ends it. */ end: string; /** Who made it and when, and what else stops with it. */ says: string }[];
  /** What else goes on, or stops, each a sentence. */
  also: readonly string[];
  /** What wasn't said, and is asked for again. */
  unheard?: string;
  /** Copies of it that stay open by themselves. */
  open?: readonly { name: string; at: string }[];
};
/** Who made something and when, in words. */
export type Maker = (by?: string | null, ms?: number | null) => string;
type Sent = { name: string };
export type StreamAccess = { keys: StreamKey[]; open_branches?: { id: string; name: string }[]; open_branches_elsewhere?: number; /** Null: it couldn't be read. */ services?: Sent[] | null; services_stop?: Sent[]; services_elsewhere?: number };
const verb = (n: number, one: string, more: string) => (n === 1 ? one : more);
const apps = (all: readonly Sent[] = []) => [...new Set(all.map((s) => s.name))];
export function streamOpens(a: StreamAccess, at: (id: string) => string, id: string, maker: Maker): Opens {
  const [on, stop] = [apps(a.services ?? []), apps(a.services_stop)];
  const [elsewhere, branches] = [a.services_elsewhere ?? 0, a.open_branches_elsewhere ?? 0];
  return {
    goes: a.keys.map((k) => ({ name: k.label || k.username, end: `${at(id)}/keys/${encodeURIComponent(k.username)}`, says: maker(k.made_by, k.created_at * 1000) })),
    also: [
      on.length > 0 && `${listed(on)} ${verb(on.length, "goes", "go")} on getting its messages.`,
      stop.length > 0 && `${listed(stop)} ${verb(stop.length, "stops", "stop")} getting its messages, because whoever set that up can't open it any more.`,
      elsewhere > 0 && `${many(elsewhere, "app")} of other projects ${verb(elsewhere, "goes", "go")} on getting them too.`,
      branches > 0 && `${many(branches, "branch", "branches")} of it in other projects ${verb(branches, "stays", "stay")} open.`,
    ].filter((s) => s !== false),
    unheard: a.services === null ? "Couldn't read which apps get its messages." : undefined,
    open: a.open_branches?.map((b) => ({ name: b.name, at: at(b.id) })),
  };
}
