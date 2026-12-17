/**
 * Bots working together, as the conversation reads it (docs/code/bots.md §4.4, §5.10–§5.13): who
 * started a turn when it wasn't the person (another bot's message, the answers coming back, roll's
 * line about a manager's goal), what a turn sent other bots, a bot's change that waits for the
 * person's yes, the agents a turn ran, a routine's schedule in words, and a manager's team in the
 * roster. Pure: the components draw what these say.
 */

import type { BotRequest, Exchange, ScheduledAsk, Turn } from "./bots-api";
import { cronText } from "./cron-text";

// ── who started a turn ──

export type TurnStart =
  /** The person's own words: their bubble. */
  | { kind: "person" }
  /** A routine's ask: roll's quiet line with its schedule. */
  | { kind: "routine" }
  /** roll carrying on after a plan's limit. */
  | { kind: "carry_on" }
  /** Another bot's message: it reads as that bot's, never the person's. */
  | { kind: "exchange"; from: string }
  /** The answers to what this bot sent, coming back: from each bot that answered. */
  | { kind: "answers"; from: string[] }
  /** roll's line about a manager's goal: no model turn, the line is the whole turn. */
  | { kind: "progress" };

/** The bots whose answers a turn of origin `bot` carries, from roll's labels ("[From @fixer · …]"), in order, once each. */
export function answeredBy(message: string): string[] {
  const out: string[] = [];
  for (const m of message.matchAll(/^\[From @([a-z0-9][a-z0-9-]*(?:\/[a-z0-9][a-z0-9-]*)?) · /gim)) if (!out.includes(m[1])) out.push(m[1]);
  return out;
}

export function turnStart(t: Pick<Turn, "origin" | "relayed_by" | "message">): TurnStart {
  if (t.origin === "carry_on") return { kind: "carry_on" };
  if (t.origin === "schedule") return { kind: "routine" };
  if (t.origin === "progress") return { kind: "progress" };
  if (t.origin === "bot") return { kind: "answers", from: answeredBy(t.message) };
  if (t.origin === "exchange") return { kind: "exchange", from: t.relayed_by ?? "a teammate" };
  return { kind: "person" };
}

// ── what a turn sent other bots ──

/** The line's verb for what was sent: asked, handed work over, or told. */
export const exchangeVerb = (mode: Exchange["mode"]) => (mode === "work" ? "Handed to" : mode === "tell" ? "Told" : "Asked");

/** Still waiting on the other bot (it moves while this is so). */
export const exchangeGoing = (x: Pick<Exchange, "state" | "mode">) => x.mode !== "tell" && (x.state === "sent" || x.state === "running");

/** How it ended, in a word, when it didn't answer (or nothing was asked back). */
export function exchangeEnd(x: Pick<Exchange, "state" | "mode">): string | null {
  if (exchangeGoing(x)) return null;
  if (x.mode === "tell") return null;
  if (x.state === "stalled") return "Stalled";
  if (x.state === "failed") return "Didn't answer";
  if (x.state === "stopped") return "Stopped";
  return null;
}

// ── a bot's change that waits for the person ──

export interface ManageAsk {
  /** The bot that asks. */
  by: string;
  /** The bot it would change. */
  target: string;
  action: "delete" | "access" | "lead" | "unlead";
  /** What will change, in one line. */
  change: string;
}

/** A bot's change to bots that needs the person's yes (§4.4: delete a bot, change its access, make it lead or stop leading), from the request's `manage`. */
export function manageOf(r: Pick<BotRequest, "kind" | "manage">): ManageAsk | null {
  const m = r.manage;
  if (r.kind !== "approval" || !m) return null;
  const [by, target] = [m.by ?? "a bot", m.bot ?? "a bot"];
  if (m.action === "delete") return { by, target, action: "delete", change: `@${target} and its chats and memory go. What it pushed stays.` };
  if (m.action === "access") return { by, target, action: "access", change: `The repositories @${target} may read and write change.` };
  const lead = m.lead !== false;
  return { by, target, action: lead ? "lead" : "unlead", change: lead ? `@${target} becomes a manager: it plans goals and hands their parts to other bots.` : `@${target} stops leading: its team reports to no one.` };
}

/** What became of an answered manage approval, for a quiet line under its turn; null while it's open or for anything else. */
export function manageOutcome(r: Pick<BotRequest, "kind" | "manage" | "state" | "answer">): string | null {
  const a = manageOf(r);
  if (!a || r.state !== "answered") return null;
  const yes = r.answer?.option === "approve";
  const t = `@${a.target}`;
  if (a.action === "delete") return yes ? `Approved: ${t} was deleted.` : `Declined: ${t} stays.`;
  if (a.action === "access") return yes ? `Approved: what ${t} may touch changed.` : `Declined: what ${t} may touch stays as it was.`;
  if (a.action === "lead") return yes ? `Approved: ${t} leads goals now.` : `Declined: ${t} doesn't lead.`;
  return yes ? `Approved: ${t} stopped leading.` : `Declined: ${t} still leads.`;
}

/** A manage approval's words: "@lead wants to delete @ivy". */
export const manageTitle = (a: ManageAsk) =>
  a.action === "delete" ? `@${a.by} wants to delete @${a.target}` : a.action === "access" ? `@${a.by} wants to change what @${a.target} may touch` : a.action === "lead" ? `@${a.by} wants @${a.target} to lead goals` : `@${a.by} wants @${a.target} to stop leading`;

// ── roll's lines about a goal ──

export interface ProgressLine {
  /** The goal's issue number, the first `#n` roll names. */
  goal: number | null;
  /** The first line, and the issues it lists under it ("- #19 …"). */
  head: string;
  items: { number: number | null; text: string }[];
}

export function progressOf(message: string): ProgressLine {
  const lines = message.split("\n").map((l) => l.trim()).filter(Boolean);
  const head = lines[0] ?? "";
  const goal = Number(/#(\d+)/.exec(head)?.[1] ?? NaN);
  const items = lines.slice(1).map((l) => {
    const text = l.replace(/^[-*]\s+/, "");
    const n = /^#(\d+)\b/.exec(text)?.[1];
    return { number: n ? Number(n) : null, text };
  });
  return { goal: Number.isFinite(goal) ? goal : null, head, items };
}

/** Text with `#n` split out, so each can be a link. */
export function issueRefs(text: string): (string | { number: number })[] {
  const out: (string | { number: number })[] = [];
  let at = 0;
  for (const m of text.matchAll(/(^|[^\w&])#(\d+)\b/g)) {
    const start = m.index! + m[1].length;
    if (start > at) out.push(text.slice(at, start));
    out.push({ number: Number(m[2]) });
    at = start + m[2].length + 1;
  }
  if (at < text.length) out.push(text.slice(at));
  return out;
}

// ── a routine in words ──

const day = 86_400_000;
/** "today 14:00", "tomorrow 9:00", "Mon 9 Dec 14:00": a moment from here, in the viewer's time. */
export function momentText(at: number, now: number): string {
  const d = new Date(at * 1000);
  const n = new Date(now * 1000);
  const time = `${d.getHours()}:${String(d.getMinutes()).padStart(2, "0")}`;
  const midnight = (x: Date) => new Date(x.getFullYear(), x.getMonth(), x.getDate()).getTime();
  const days = Math.round((midnight(d) - midnight(n)) / day);
  if (days === 0) return `today ${time}`;
  if (days === 1) return `tomorrow ${time}`;
  return `${d.toLocaleDateString("en-GB", { weekday: "short", day: "numeric", month: "short" })} ${time}`;
}

/**
 * A routine's schedule as a person says it: "Every weekday at 9:00", "Every Monday at 9:00",
 * "Once, tomorrow 14:00" (once it ran: "Ran once"). The cron in its own words when it's one the
 * words don't cover.
 */
export function routineWhen(x: Pick<ScheduledAsk, "cron" | "once" | "next_run_at" | "enabled">, now: number): string {
  if (x.once) return x.enabled && x.next_run_at ? `Once, ${momentText(x.next_run_at, now)}` : "Ran once";
  const words = cronText(x.cron);
  if (!words) return x.cron;
  const hour = (s: string) => s.replace(/\b0(\d):/g, "$1:");
  const m = /^(Daily|Weekdays|Weekends|(\w+)days|(\w+)s) at (.+)$/.exec(words);
  if (!m) return hour(words);
  const at = hour(m[4]);
  if (m[1] === "Daily") return `Every day at ${at}`;
  if (m[1] === "Weekdays") return `Every weekday at ${at}`;
  if (m[1] === "Weekends") return `Every weekend at ${at}`;
  return `Every ${m[1].replace(/s$/, "")} at ${at}`;
}

export const CONDITIONS: Record<Extract<NonNullable<ScheduledAsk["only_if"]>, string>, string> = {
  default_branch_moved: "only if the default branch moved",
  open_changes: "only if there are open changes",
};

/** A routine's check before the model, in words. */
export function conditionText(c: NonNullable<ScheduledAsk["only_if"]>): string {
  return typeof c === "string" ? CONDITIONS[c] : `only if ${c.service}'s ${c.environment} is failing`;
}

// ── a manager's team in the roster ──

export interface Grouped<T> {
  item: T;
  /** 0 at the top level; a report sits one step under its manager. */
  depth: number;
  /** A manager's team as shown under it (its reports, and theirs). */
  team: number;
}

/**
 * Rows grouped under their managers, keeping the order they came in: a manager's row, then the
 * bots that report to it (each followed by its own team), then the next top-level row. A bot whose
 * manager isn't in the list stays at the top. `folded` managers keep their count and hide their team.
 */
export function groupTeams<T>(rows: readonly T[], key: (r: T) => { id: string; owner: string; handle: string; reports_to: string | null }, folded: (id: string) => boolean = () => false): Grouped<T>[] {
  const same = (a: string, b: string) => a.toLowerCase() === b.toLowerCase();
  const byKey = rows.map((r) => ({ r, k: key(r) }));
  const managerOf = (k: ReturnType<typeof key>) => (k.reports_to ? byKey.find((x) => same(x.k.owner, k.owner) && same(x.k.handle, k.reports_to!) && x.k.id !== k.id) : undefined);
  const under = new Map<string, typeof byKey>();
  const top: typeof byKey = [];
  for (const x of byKey) {
    const m = managerOf(x.k);
    if (m) under.set(m.k.id, [...(under.get(m.k.id) ?? []), x]);
    else top.push(x);
  }
  const out: Grouped<T>[] = [];
  const seen = new Set<string>();
  const size = (id: string, path: Set<string>): number => (under.get(id) ?? []).reduce((n, x) => (path.has(x.k.id) ? n : n + 1 + size(x.k.id, new Set([...path, x.k.id]))), 0);
  const walk = (x: (typeof byKey)[number], depth: number) => {
    if (seen.has(x.k.id)) return;
    seen.add(x.k.id);
    out.push({ item: x.r, depth, team: size(x.k.id, new Set([x.k.id])) });
    if (folded(x.k.id)) return void markSeen(x.k.id);
    for (const c of under.get(x.k.id) ?? []) walk(c, depth + 1);
  };
  const markSeen = (id: string) => {
    for (const c of under.get(id) ?? []) if (!seen.has(c.k.id)) (seen.add(c.k.id), markSeen(c.k.id));
  };
  for (const x of top) walk(x, 0);
  // A loop with no way in from the top (the server refuses one; a stale record could make it): still listed.
  for (const x of byKey) walk(x, 0);
  return out;
}
