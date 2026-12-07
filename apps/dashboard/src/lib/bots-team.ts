/**
 * The viewer's bots as teammates (docs/code/bots.md §10.2): every bot they can use (their own and
 * their orgs'), each with the sessions it has going, kept live on every dashboard page. One store,
 * read by the sidebar's Bots section and the teammate panel; the document's root follows it
 * (`useTeamFollow`) so a navigation never drops it. Bots and their sessions move on their owners'
 * agents streams (`bots-live.ts`: the one connection per owner), whole records, newest wins; it's
 * read again only while a stream is down.
 *
 * `teamRow` says what a bot's row shows, pure: where it sorts (asking you, working, on hold, idle,
 * off), its face's state and activity, and one line of what it's doing right now.
 */

import { useEffect, useSyncExternalStore } from "react";
import type { BotRow, DisplayState, InboxItem, SessionView, Turn } from "./bots-api";
import type { BotLiveEvent } from "./bots-events";
import { activeTurn, live, planOf, stepLine } from "./bot-state";
import { activityOf, type Activity } from "./bot-activity";
import { newer, useBotStream, usePollWhenDown } from "./bots-live";
import { useInbox } from "./bots-inbox";
import { setKnownBots } from "./bots-panel";
import { assignColors } from "./bot-color";

export interface TeamState {
  status: "idle" | "loading" | "ready" | "absent" | "error";
  /** The owners read, viewer first: the key of what's loaded. */
  owners: string[];
  bots: BotRow[];
  /** Each bot's sessions that are going (by bot id), newest first. */
  sessions: Record<string, SessionView[]>;
  error: string | null;
}

const EMPTY: TeamState = { status: "idle", owners: [], bots: [], sessions: {}, error: null };
let state: TeamState = EMPTY;
const listeners = new Set<() => void>();
function set(next: Partial<TeamState>) {
  state = { ...state, ...next };
  // Colours for the bots that have none of their own, so neighbours never match by chance.
  if (next.bots) assignColors(state.bots);
  listeners.forEach((l) => l());
}
const subscribe = (l: () => void) => {
  listeners.add(l);
  return () => void listeners.delete(l);
};

const same = (a: string, b: string) => a.toLowerCase() === b.toLowerCase();
setKnownBots((owner, handle) => state.bots.some((b) => same(b.owner, owner) && same(b.handle, handle)));

export function useTeam(): TeamState {
  return useSyncExternalStore(subscribe, () => state, () => EMPTY);
}

/** One bot from the team, if the viewer works with it. */
export function teamBot(s: TeamState, owner: string, handle: string): BotRow | null {
  return s.bots.find((b) => same(b.owner, owner) && same(b.handle, handle)) ?? null;
}

const going = (s: SessionView) => s.open && live(s.display);

let reading = 0;
/** Read every owner's bots, and the sessions of each that's busy. */
export async function loadTeam(owners: string[]): Promise<void> {
  const mine = ++reading;
  const first = state.owners.join() !== owners.join() || state.status === "idle" || state.status === "error";
  if (first) set({ status: state.status === "ready" && state.owners.join() === owners.join() ? "ready" : "loading", owners, error: null });
  try {
    const { viewerBots } = await import("./bots-api");
    const lists = await Promise.all(owners.map((o) => viewerBots.bots(o).catch((e: unknown) => (missing(e) ? null : Promise.reject(e)))));
    if (mine !== reading) return;
    if (lists.every((l) => l === null)) return set({ status: "absent", bots: [], sessions: {}, owners });
    const bots = lists.flatMap((l) => l ?? []);
    const busy = bots.filter((b) => b.state === "active" && !b.estop && (b.busy > 0 || live(b.display)));
    const found = await Promise.all(busy.map((b) => sessionsOf(b).catch(() => [] as SessionView[])));
    if (mine !== reading) return;
    const sessions: Record<string, SessionView[]> = {};
    busy.forEach((b, i) => {
      // A session the stream moved on since this read began keeps the stream's copy.
      const kept = state.sessions[b.id] ?? [];
      const read = found[i].map((s) => {
        const k = kept.find((x) => x.id === s.id);
        return k && newer(s, k) ? k : s;
      });
      if (read.length) sessions[b.id] = read;
    });
    set({ status: "ready", owners, bots: bots.map((b) => keepNewer(b)), sessions, error: null });
  } catch (e) {
    if (mine !== reading) return;
    set({ status: state.status === "ready" ? "ready" : "error", error: e instanceof Error ? e.message : String(e) });
  }
}

const missing = (e: unknown) => typeof e === "object" && e !== null && "status" in e && [404, 405, 501].includes((e as { status: number }).status);
const keepNewer = (b: BotRow) => {
  const shown = state.bots.find((x) => x.id === b.id);
  return shown && newer(b, shown) ? shown : b;
};

/** A busy bot's open sessions that are going, read whole (their live step and plan). */
async function sessionsOf(b: BotRow): Promise<SessionView[]> {
  const { viewerBots } = await import("./bots-api");
  const open = (await viewerBots.botSessions(b.owner, b.handle, true)) ?? [];
  const live3 = open.filter((s) => s.open && live(s.display)).sort((x, y) => y.updated_at - x.updated_at).slice(0, 3);
  const whole = await Promise.all(live3.map((s) => viewerBots.session(b.owner, b.handle, s.id).catch(() => null)));
  return whole.filter((s): s is SessionView => !!s && going(s));
}

/**
 * A bots event from any owner's stream: a bot's record, or one of its sessions (kept while it's
 * going, dropped when it ends). A session for a bot the team doesn't know yet (made elsewhere)
 * reads the team again.
 */
export function applyTeamEvent(ev: BotLiveEvent) {
  if (state.status !== "ready") return;
  if (ev.type === "bot") {
    const nb = ev.bot;
    if (!state.owners.some((o) => same(o, nb.owner))) return;
    const shown = state.bots.find((b) => b.id === nb.id);
    if (shown && !newer(shown, nb)) return;
    set({ bots: shown ? state.bots.map((b) => (b.id === nb.id ? nb : b)) : [...state.bots, nb] });
    return;
  }
  if (ev.type !== "bot_session") return;
  const s = ev.session;
  if (!state.bots.some((b) => b.id === s.bot)) return;
  const list = state.sessions[s.bot] ?? [];
  const shown = list.find((x) => x.id === s.id);
  if (shown && !newer(shown, s)) return;
  const rest = list.filter((x) => x.id !== s.id);
  const next = going(s) ? [s, ...rest].sort((a, b) => b.updated_at - a.updated_at) : rest;
  if (!shown && !going(s)) return;
  set({ sessions: { ...state.sessions, [s.bot]: next } });
}

/** Put a bot's record in at once (an answer to pause, resume or stop), before its event says so. */
export function putTeamBot(b: BotRow) {
  if (!state.bots.some((x) => x.id === b.id)) return;
  set({ bots: state.bots.map((x) => (x.id === b.id ? { ...x, ...b } : x)) });
}

/** A bot just made here: in the team at once (its owner's stream says so a moment later). */
export function addTeamBot(b: BotRow) {
  if (state.bots.some((x) => x.id === b.id)) return putTeamBot(b);
  if (state.status === "ready") set({ bots: [...state.bots, b] });
}

/** A bot just removed here: out of the team at once. */
export function dropTeamBot(id: string) {
  if (state.bots.some((x) => x.id === id)) set({ bots: state.bots.filter((x) => x.id !== id) });
}

/** Put a session in at once (it was read or answered), as an event would. */
export function putTeamSession(s: SessionView) {
  applyTeamEvent({ type: "bot_session", session: s });
}

/**
 * Follow the team while `owners` are known (the viewer, then their orgs): read it, hold the owners'
 * streams (Needs you stops its own polling while they're all live), and read it again only while
 * one is down.
 */
export function useTeamFollow(owners: string[]) {
  const key = owners.join("\n");
  useEffect(() => {
    if (key) void loadTeam(key.split("\n"));
  }, [key]);
  const ready = useSyncExternalStore(subscribe, () => state.status === "ready", () => false);
  const streamed = useBotStream(ready ? owners : [], applyTeamEvent, true);
  usePollWhenDown(streamed || !key, () => key && void loadTeam(key.split("\n")), 60_000);
}

/** For tests. */
export function resetTeam(next: Partial<TeamState> = {}) {
  state = { ...EMPTY, ...next };
  listeners.forEach((l) => l());
}

// ── a bot's row ──

export type RowKind = "asks" | "working" | "held" | "idle" | "off";
const RANK: Record<RowKind, number> = { asks: 0, working: 1, held: 2, idle: 3, off: 4 };

export interface TeamRow {
  bot: BotRow;
  kind: RowKind;
  /** The face's state (the ring or dot); none for an idle bot whose last work went well. */
  state: DisplayState | undefined;
  activity: Activity | null;
  asleep: boolean;
  /** What it's doing, in a few words ("Reading", "Asks: keep going?"); null when there's nothing to say. */
  line: string | null;
  /** What the line's verb acts on, in mono when `code` ("src/lib.rs", "cargo test"). */
  arg: string | null;
  code: boolean;
  tone: "accent" | "muted" | "danger";
  /** A working bot's clock starts here (Unix seconds). */
  since: number | null;
  /** A held one counts down to here, when it's within the hour. */
  until: number | null;
  /** The session the row is about: the one asking, else the one it's working on. */
  session: SessionView | null;
  /** The viewer's request it opens on, when it asks them. */
  ask: InboxItem | null;
}

const RUNNING: ReadonlySet<Turn["state"]> = new Set(["queued", "dispatching", "running", "stopping"]);

/**
 * What a bot's row says. `asks` are the viewer's open requests (Needs you); `ownerStopped` is its
 * owner's emergency stop.
 */
/** What a waiting request asks, in the row's few words: a question's own words, else what it is ("Approve the plan?"). */
export function askLine(r: InboxItem["request"]): string {
  const asked = r.kind === "question" ? r.body.split("\n").find((l) => l.trim())?.trim() : null;
  return `Asks: ${asked || r.title}`;
}

export function teamRow(bot: BotRow, sessions: readonly SessionView[], asks: readonly InboxItem[], now: number, ownerStopped = false, me: string | null = null): TeamRow {
  const base = { bot, activity: null, asleep: false, arg: null, code: false, since: null, until: null, session: null, ask: null } as const;
  if (bot.estop || ownerStopped || bot.state === "stopped") return { ...base, kind: "off", state: undefined, asleep: true, line: "Stopped", tone: "muted" };
  if (bot.state !== "active") return { ...base, kind: "off", state: undefined, asleep: true, line: "Paused", tone: "muted" };
  const ask = asks.find((i) => i.bot.id === bot.id && i.request.state === "open") ?? null;
  if (ask) {
    const session = sessions.find((s) => s.id === ask.request.session) ?? null;
    return { ...base, kind: "asks", state: "needs_you", line: askLine(ask.request), tone: "accent", session, ask };
  }
  const order = [...sessions].sort((a, b) => weight(a) - weight(b) || b.updated_at - a.updated_at);
  const s = order[0];
  if (s) {
    const t = activeTurn(s.turns);
    if (s.display === "blocked" || t?.state === "held") {
      const at = t?.resume_at ?? s.held?.resume_at ?? null;
      const soon = at != null && at > now && at - now <= 3600;
      return { ...base, kind: "held", state: "blocked", line: "On hold", tone: "muted", until: soon ? at : null, session: s };
    }
    if (s.display === "needs_you") {
      const who = s.waiting_for ?? s.requests.find((r) => r.state === "open")?.for_user ?? null;
      // The viewer's own request isn't in Needs you any more: they just answered it, and it's carrying on.
      if (me && who && same(who, me)) return { ...base, kind: "working", state: "thinking", line: "Carrying on", tone: "accent", since: t?.started_at ?? t?.created_at ?? null, session: s };
      return { ...base, kind: "held", state: "needs_you", line: who ? `Waits for @${who}` : "Waits for an answer", tone: "muted", session: s };
    }
    const since = t?.started_at ?? t?.created_at ?? null;
    const step = s.live?.step ?? null;
    if (step && step.status === "running") {
      const l = stepLine(step);
      return { ...base, kind: "working", state: "working", activity: activityOf(step), line: l.verb, arg: l.arg || null, code: l.code, tone: "accent", since, session: s };
    }
    if (t?.state === "running" && t.reply) return { ...base, kind: "working", state: "thinking", activity: "writing", line: "Writing its answer", tone: "accent", since, session: s };
    if (t?.state === "queued") return { ...base, kind: "working", state: "thinking", line: "Queued", tone: "accent", since, session: s };
    if (t && RUNNING.has(t.state)) {
      const now_ = planOf(s).find((p) => p.status === "in_progress");
      return { ...base, kind: "working", state: "thinking", line: t.state === "stopping" ? "Stopping" : (now_?.text ?? "Thinking"), tone: "accent", since, session: s };
    }
  }
  if (bot.waiting) {
    const at = bot.waiting.resume_at;
    const soon = at != null && at > now && at - now <= 3600;
    return { ...base, kind: "held", state: "blocked", line: "On hold", tone: "muted", until: soon ? at : null };
  }
  if (bot.busy > 0) return { ...base, kind: "working", state: bot.display === "working" ? "working" : "thinking", line: "Working", tone: "accent" };
  if (bot.display === "failed") return { ...base, kind: "idle", state: "failed", line: "Its last work failed", tone: "danger" };
  if (bot.display === "stopped") return { ...base, kind: "idle", state: "stopped", line: "Stopped", tone: "muted" };
  return { ...base, kind: "idle", state: undefined, line: null, tone: "muted" };
}

/** Which of a bot's sessions its row is about: one waiting on someone, then one working, then the rest. */
const weight = (s: SessionView) => (s.display === "needs_you" ? 0 : s.display === "working" || s.display === "thinking" ? 1 : 2);

/** The rows in the section's order: asking you, working, on hold, idle, off; by name within each. */
export function teamRows(s: Pick<TeamState, "bots" | "sessions">, asks: readonly InboxItem[], now: number, stopped: (owner: string) => boolean = () => false, me: string | null = null): TeamRow[] {
  return s.bots
    .map((b) => teamRow(b, s.sessions[b.id] ?? [], asks, now, stopped(b.owner), me))
    .sort((a, b) => RANK[a.kind] - RANK[b.kind] || a.bot.display_name.localeCompare(b.bot.display_name) || a.bot.handle.localeCompare(b.bot.handle));
}

/**
 * A bot's head as the sidebar's row has it (its state, what it's doing, asleep), for the same bot
 * shown anywhere else: a mention list, a goal's lane, its profile. Null for a bot the team doesn't
 * follow (someone else's), whose head keeps what its page knows.
 */
export function useTeamFace(owner: string, handle: string): Pick<TeamRow, "state" | "activity" | "asleep"> | null {
  const team = useTeam();
  const inbox = useInbox(false);
  const bot = teamBot(team, owner, handle);
  if (!bot) return null;
  const r = teamRow(bot, team.sessions[bot.id] ?? [], inbox.items, Math.floor(Date.now() / 1000));
  return { state: r.state, activity: r.activity, asleep: r.asleep };
}
