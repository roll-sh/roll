/**
 * Bots working together, as the conversation reads it (docs/code/bots.md §4.4, §5.10–§5.13): who
 * started a turn when it wasn't the person (another bot's message, the answers coming back, roll's
 * line about a manager's goal), what a turn sent other bots, a bot's change that waits for the
 * person's yes, the agents a turn ran, a routine's schedule in words, and the
 * roster's order. Pure: the components draw what these say.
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
  /** `other`: one these words don't know (a routine's, a later one): the server's title and body say it. */
  action: "delete" | "access" | "lead" | "unlead" | "other";
  title: string;
  /** What will change, in one line; null when only the server's words say it. */
  change: string | null;
}

/**
 * A bot's change that needs the person's yes (§4.4), from the request's `manage`. Its own words are
 * only for what it knows (delete a bot, change its access, make it lead or stop leading); any other
 * is the server's title and body, never a guess.
 */
export function manageOf(r: Pick<BotRequest, "kind" | "manage" | "title">): ManageAsk | null {
  const m = r.manage;
  if (r.kind !== "approval" || !m) return null;
  const [by, target] = [m.by ?? "a bot", m.bot ?? "a bot"];
  const ask = { by, target, title: r.title };
  if (m.action === "delete") return { ...ask, action: "delete", title: `@${by} wants to delete @${target}`, change: `@${target} and its chats and memory go. What it pushed stays.` };
  if (m.action === "access") return { ...ask, action: "access", title: `@${by} wants to change what @${target} may touch`, change: `The repositories @${target} may read and write change.` };
  if (m.action === "can_lead" && m.lead === true) return { ...ask, action: "lead", title: `@${by} wants @${target} to lead goals`, change: `@${target} becomes a manager: it plans goals and hands their parts to other bots.` };
  if (m.action === "can_lead" && m.lead === false) return { ...ask, action: "unlead", title: `@${by} wants @${target} to stop leading`, change: `@${target} stops leading: its team reports to no one.` };
  return { ...ask, action: "other", change: null };
}

/** What became of an answered manage approval, for a quiet line under its turn; null while it's open or for anything else. */
export function manageOutcome(r: Pick<BotRequest, "kind" | "manage" | "title" | "state" | "answer">): string | null {
  const a = manageOf(r);
  if (!a || r.state !== "answered") return null;
  const yes = r.answer?.option === "approve";
  const t = `@${a.target}`;
  // The yes was given, and roll couldn't make the change.
  if (yes && r.manage?.error) return `Not done: ${a.title}. ${r.manage.error}`;
  if (a.action === "delete") return yes ? `Approved: ${t} was deleted.` : `Declined: ${t} stays.`;
  if (a.action === "access") return yes ? `Approved: what ${t} may touch changed.` : `Declined: what ${t} may touch stays as it was.`;
  if (a.action === "lead") return yes ? `Approved: ${t} leads goals now.` : `Declined: ${t} doesn't lead.`;
  if (a.action === "unlead") return yes ? `Approved: ${t} stopped leading.` : `Declined: ${t} still leads.`;
  return `${yes ? "Approved" : "Declined"}: ${a.title}`;
}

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
/** "today 14:00", "tomorrow 9:00", "Mon, Dec 9, 14:00": a moment from here, in the viewer's time. */
export function momentText(at: number, now: number): string {
  const d = new Date(at * 1000);
  const n = new Date(now * 1000);
  const time = `${d.getHours()}:${String(d.getMinutes()).padStart(2, "0")}`;
  const midnight = (x: Date) => new Date(x.getFullYear(), x.getMonth(), x.getDate()).getTime();
  const days = Math.round((midnight(d) - midnight(n)) / day);
  if (days === 0) return `today ${time}`;
  if (days === 1) return `tomorrow ${time}`;
  return `${d.toLocaleDateString("en-US", { weekday: "short", day: "numeric", month: "short" })}, ${time}`;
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

// ── the roster's order ──

export interface RosterKey {
  id: string;
  owner: string;
  handle: string;
  reports_to: string | null;
  created_at: number;
  /** When the viewer and the bot last talked (Unix seconds); 0 for never. */
  talked: number;
}

/**
 * The sidebar's bots in the order they stand in, which nobody has to arrange (docs/code/bots.md
 * §10.2): the managers, oldest first; the bots that report to nobody, the last talked with first;
 * then the managers' teams, each together. A bot whose manager isn't in the list reports to nobody.
 */
export function rosterOrder<T>(rows: readonly T[], key: (r: T) => RosterKey): T[] {
  const same = (a: string, b: string) => a.toLowerCase() === b.toLowerCase();
  const all = rows.map((r) => ({ r, k: key(r) }));
  type Item = (typeof all)[number];
  const older = (a: Item, b: Item) => a.k.created_at - b.k.created_at || a.k.id.localeCompare(b.k.id);
  const manager = new Map(all.map((x) => [x, x.k.reports_to ? all.find((m) => m !== x && same(m.k.owner, x.k.owner) && same(m.k.handle, x.k.reports_to!)) : undefined]));
  const leads = new Set(manager.values());
  const top = all.filter((x) => !manager.get(x));
  return [
    ...top.filter((x) => leads.has(x)).sort(older),
    ...top.filter((x) => !leads.has(x)).sort((a, b) => b.k.talked - a.k.talked || older(a, b)),
    ...all.filter((x) => manager.get(x)).sort((a, b) => older(manager.get(a)!, manager.get(b)!) || older(a, b)),
  ].map((x) => x.r);
}
