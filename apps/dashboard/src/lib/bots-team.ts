/**
 * The viewer's bots as teammates (docs/code/bots.md §10.2): every bot they can use (their own and
 * their orgs'), each with the sessions it has going, kept live on every dashboard page. One store,
 * read by the sidebar's Bots section and the teammate panel; the document's root follows it
 * (`useTeamFollow`) so a navigation never drops it. Bots and their sessions move on their owners'
 * agents streams (`bots-live.ts`: the one connection per owner), whole records, newest wins; it's
 * read again while a stream is down and when it reconnects.
 *
 * `teamRow` says what a bot's row shows, pure: where it sorts (asking you, working, on hold, idle,
 * off), its face's state and activity, and one line of what it's doing right now.
 */

import { useEffect, useRef, useSyncExternalStore } from "react";
import type { BotRequest, BotRow, Chat, ChatLast, ChatSummary, DisplayState, InboxItem, ManageRequest, SessionView, Turn } from "./bots-api";
import type { BotLiveEvent } from "./bots-events";
import { activeTurn, live, planOf, reported, STATES, stepLine } from "./bot-state";
import { activityOf, type Activity } from "./bot-activity";
import { newer, readOrder, useBotStream, usePollWhenDown } from "./bots-live";
import { refreshInbox, useInbox } from "./bots-inbox";
import { setKnownBots } from "./bots-panel";
import { assignLooks } from "./bot-color";
import { blockerOf } from "./bot-blocker";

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
  // Carry saved faces and assigned colours through to pages that have only the handle.
  if (next.bots) assignLooks(state.bots);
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

// A chat stays open after a reply. Its summary survives in the roster when we drop the
// finished session, so a late read of the same turn can't put it back.
function superseded(chat: BotRow["chat"], s: SessionView | ChatSummary): boolean {
  if (!chat || chat.id !== s.id || !live(s.display)) return false;
  const order = readOrder(chat, s);
  if (order < 0) return false;
  if (!live(chat.display)) return true;
  if (order > 0 && (s.display === "needs_you") !== (chat.display === "needs_you")) return true;
  // A report can leave a question or approval open after its turn has finished.
  return chat.active === false && ("turns" in s ? !!activeTurn(s.turns) : s.active === true);
}

const going = (s: SessionView, bot: BotRow) => s.open && live(s.display) && !superseded(bot.chat, s);
const byLatest = (a: SessionView, b: SessionView) => b.updated_at - a.updated_at;
const hasActivity = (b: BotRow) => b.state === "active" && !b.estop && (b.busy > 0 || live(b.display) || (!!b.chat && live(b.chat.display)));

function withSummary(bot: BotRow, chat: BotRow["chat"], sessions: readonly SessionView[] = []): BotRow {
  const previous = bot.chat;
  if (!chat || superseded(previous, chat) || !newer(previous, chat)) return bot;
  // The chat can move before the bot's next count arrives. Update just this chat's
  // contribution, keeping any other work (including other people's private chats).
  const newerCount = bot.as_of != null && chat.as_of != null && bot.as_of > chat.as_of;
  if (newerCount || previous === undefined || (previous && previous.id !== chat.id)) return { ...bot, chat };
  // An older server omits active. Its waiting state alone doesn't tell us whether a turn exists.
  const counted = previous?.active ?? (previous !== null && (STATES[previous.display].busy || sessions.some((s) => s.id === chat.id && activeTurn(s.turns))));
  const active = chat.active ?? (live(chat.display) && (counted || STATES[chat.display].busy));
  const busy = Math.max(0, bot.busy + Number(active) - Number(counted));
  if (counted && !active && !busy) {
    const display = STATES[bot.display].busy || bot.waiting ? "done" : bot.display;
    return { ...bot, chat, busy, display, waiting: null };
  }
  return { ...bot, chat, busy };
}

/** Bot and personal chat are read separately. The owner's stream omits the chat altogether. */
export function mergeBot(shown: BotRow | null | undefined, next: BotRow): BotRow {
  if (!shown) return next;
  if (!newer(shown, next)) return withSummary(shown, next.chat);
  if (!shown.chat) return next;
  // A list read before the first message can still be in flight when its reply arrives.
  if (next.chat === null) {
    const beforeFirst = shown.chat.as_of != null && next.as_of != null && shown.chat.as_of > next.as_of;
    return beforeFirst ? withSummary(next, shown.chat) : next;
  }
  // The owner's second copy of the count lacks the private summary. Keep its adjusted
  // activity, but still accept changes to the bot itself (including a stop).
  if (next.chat === undefined) {
    if (next.as_of == null || next.as_of !== shown.as_of) return { ...next, chat: shown.chat };
    const merged = { ...next, chat: shown.chat, busy: shown.busy, display: shown.display, waiting: shown.waiting };
    return newer(shown, merged) ? merged : shown;
  }
  return readOrder(shown.chat, next.chat) > 0 || superseded(shown.chat, next.chat) ? withSummary(next, shown.chat) : next;
}

/** A read started before an answer can arrive after it. Closed requests never reopen. */
function mergeSession(shown: SessionView | undefined, next: SessionView): SessionView {
  if (!shown) return next;
  if (!newer(shown, next)) return shown;
  if (!next.requests.some((r) => r.state === "open")) return next;
  const closed = new Map(shown.requests.filter((r) => r.state !== "open").map((r) => [r.id, r]));
  if (!closed.size) return next;
  return { ...next, requests: next.requests.map((r) => (r.state === "open" ? closed.get(r.id) ?? r : r)) };
}

let reading = 0;
/** Read every owner's bots, and the sessions of each that's busy. */
export async function loadTeam(owners: string[]): Promise<void> {
  const mine = ++reading;
  if (owners[0] !== state.owners[0]) set({ ...EMPTY, status: "loading", owners });
  else if (state.owners.join() !== owners.join() || state.status === "idle" || state.status === "error") set({ status: "loading", owners, error: null });
  const before = state.sessions;
  try {
    const { viewerBots } = await import("./bots-api");
    const lists = await Promise.all(owners.map((o) => viewerBots.bots(o).catch((e: unknown) => (missing(e) ? null : Promise.reject(e)))));
    if (mine !== reading) return;
    if (lists.every((l) => l === null)) return set({ status: "absent", bots: [], sessions: {}, owners });
    const bots = lists.flatMap((l) => l ?? []);
    const pages = await Promise.all(bots.map((b) => (hasActivity(b) ? sessionsOf(b).catch(() => []) : [])));
    if (mine !== reading) return;
    const sessions: Record<string, SessionView[]> = {};
    const latest = bots.map((b, i) => {
      const read = pages[i];
      const chat = read.find((s) => s.subject.kind === "chat");
      const current = mergeBot(state.bots.find((x) => x.id === b.id), b);
      const kept = state.sessions[b.id] ?? [];
      const bot = withSummary(current, chat?.summary, kept);
      // The stream can update a session or start a new one while the list is loading.
      const byId = new Map(read.map((s) => [s.id, s]));
      for (const s of kept) {
        const page = byId.get(s.id);
        if (page) byId.set(s.id, mergeSession(s, page));
        else if (!before[b.id]?.includes(s)) byId.set(s.id, s);
      }
      const active = [...byId.values()].filter((s) => going(s, bot));
      if (active.length) sessions[b.id] = active.sort(byLatest);
      return bot;
    });
    set({ status: "ready", owners, bots: latest, sessions, error: null });
  } catch (e) {
    if (mine !== reading) return;
    set({ status: state.status === "ready" ? "ready" : "error", error: e instanceof Error ? e.message : String(e) });
  }
}

const missing = (e: unknown) => typeof e === "object" && e !== null && "status" in e && [404, 405, 501].includes((e as { status: number }).status);

/**
 * A busy bot's sessions that are going, read whole (their live step and plan): its work, and the
 * viewer's own chat with it when that's what's going (a chat is never in its work list).
 */
async function sessionsOf(b: BotRow): Promise<SessionView[]> {
  const { viewerBots } = await import("./bots-api");
  const open = b.busy > 0 || live(b.display) ? ((await viewerBots.botSessions(b.owner, b.handle, true)) ?? []) : [];
  const live3 = open.filter((s) => s.open && live(s.display)).sort((x, y) => y.updated_at - x.updated_at).slice(0, 3);
  const whole = await Promise.all([
    ...live3.map((s) => viewerBots.session(b.owner, b.handle, s.id).catch(() => null)),
    b.chat && live(b.chat.display) ? viewerBots.chat(b.owner, b.handle, null, 5).catch(() => null) : null,
  ]);
  return whole.filter((s): s is SessionView => s?.id != null);
}

/** Publish a bot and its live sessions together, whichever event brought the latest chat summary. */
function updateBot(shown: BotRow, bot: BotRow, session?: SessionView) {
  const list = state.sessions[bot.id] ?? [];
  const prev = session && list.find((s) => s.id === session.id);
  const incoming = session && mergeSession(prev, session);
  if (bot === shown && incoming === prev) return;
  const active = list.filter((s) => s.id !== incoming?.id && going(s, bot));
  const add = incoming && going(incoming, bot);
  const changed = active.length !== list.length || add;
  if (!changed && bot === shown) return;
  if (add) active.push(incoming);
  set({
    ...(bot !== shown && { bots: state.bots.map((b) => (b.id === bot.id ? bot : b)) }),
    ...(changed && { sessions: { ...state.sessions, [bot.id]: active.sort(byLatest) } }),
  });
}

/**
 * A bots event from any owner's stream: a bot's record, or one of its sessions (kept while it's
 * going, dropped when it ends).
 */
export function applyTeamEvent(ev: BotLiveEvent) {
  if (state.status !== "ready") return;
  if (ev.type === "bot") {
    if (!state.owners.some((o) => same(o, ev.bot.owner))) return;
    const shown = state.bots.find((b) => b.id === ev.bot.id);
    if (!shown) return set({ bots: [...state.bots, ev.bot] });
    return updateBot(shown, mergeBot(shown, ev.bot));
  }
  if (ev.type === "bot_request") return putTeamAnswer(ev.item.request, ev.item.bot.id);
  if (ev.type !== "bot_session") return;
  const s = ev.session;
  const bot = state.bots.find((b) => b.id === s.bot);
  if (!bot) return;
  updateBot(bot, s.subject.kind === "chat" ? withSummary(bot, s.summary, state.sessions[s.bot]) : bot, s);
}

/** An answer can reach the inbox or its sender before the session's next update. */
export function putTeamAnswer(answer: BotRequest, bot?: string) {
  if (answer.state === "open") return;
  const sessions = bot ? state.sessions[bot] : Object.values(state.sessions).flat();
  const s = sessions?.find((x) => x.id === answer.session);
  if (!s?.requests.some((r) => r.id === answer.id && r.state === "open")) return;
  putTeamSession({ ...s, requests: s.requests.map((r) => (r.id === answer.id ? answer : r)) });
}

/** Put a bot's record in at once (an answer to pause, resume or stop), before its event says so. */
export function putTeamBot(b: BotRow) {
  const shown = state.bots.find((x) => x.id === b.id);
  if (shown) updateBot(shown, mergeBot(shown, { ...shown, ...b }));
}

/** Something changed the viewer's chat with a bot elsewhere (Start fresh from the sidebar): whoever shows it reads it again. */
const chatReaders = new Map<string, Set<() => void>>();
export function onChatChanged(bot: string, read: () => void): () => void {
  const set_ = chatReaders.get(bot) ?? new Set();
  set_.add(read);
  chatReaders.set(bot, set_);
  return () => void set_.delete(read);
}
export function chatChanged(bot: string) {
  chatReaders.get(bot)?.forEach((f) => f());
}

/** The viewer read their chat with a bot: its unread mark goes at once (the server's read says so too). */
export function markChatRead(bot: string) {
  const b = state.bots.find((x) => x.id === bot);
  if (b?.chat?.unread) set({ bots: state.bots.map((x) => (x.id === bot && x.chat ? { ...x, chat: { ...x.chat, unread: 0 } } : x)) });
}

/** A chat is a session once it has an id. Keep the stream's object when both listeners see it. */
const hasSession = (chat: Chat): chat is Chat & SessionView => chat.id != null;

export function putTeamChat(bot: string, c: Chat) {
  if (c.bot === bot && hasSession(c)) putTeamSession(c);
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

/**
 * A bot's change to bots the viewer just approved (§4.4): no event says so, so the roster follows
 * at once (a deleted bot goes; a bot with new access or a lead's role is read again).
 */
export async function afterManage(owner: string, m: ManageRequest) {
  const b = m.bot ? teamBot(state, owner, m.bot) : null;
  if (!b) return;
  if (m.action === "delete") return dropTeamBot(b.id);
  try {
    const { viewerBots } = await import("./bots-api");
    putTeamBot(await viewerBots.appBot(owner, b.handle));
  } catch {}
}

/** A bot (`owner/handle`) made on the viewer's yes to a card (§4.5): in the roster at once. */
export async function afterPlaced(made: string) {
  const [owner, handle] = made.split("/");
  try {
    const { viewerBots } = await import("./bots-api");
    addTeamBot(await viewerBots.appBot(owner, handle));
  } catch {}
}

/** Put a session in at once (it was read or answered), as an event would. */
export function putTeamSession(s: SessionView) {
  applyTeamEvent({ type: "bot_session", session: s });
}

/**
 * Follow the team while `owners` are known (the viewer, then their orgs): read it, hold the owners'
 * streams (Needs you stops its own polling while they're all live), and catch up after outages.
 */
export function useTeamFollow(owners: string[]) {
  const key = owners.join("\n");
  useEffect(() => {
    if (key) void loadTeam(key.split("\n"));
  }, [key]);
  const ready = useSyncExternalStore(subscribe, () => state.status === "ready", () => false);
  const streamed = useBotStream(ready ? owners : [], applyTeamEvent, true);
  // Bot events aren't replayed by the agents snapshot. Catch up even after a short outage.
  const connected = useRef<string | null>(null);
  useEffect(() => {
    if (!streamed || !key) return;
    // On first connect only a busy roster can have missed the end of a turn during loading.
    if (connected.current === key || state.bots.some(hasActivity)) {
      void loadTeam(key.split("\n"));
      void refreshInbox();
    }
    connected.current = key;
  }, [streamed, key]);
  usePollWhenDown(streamed || !key, () => key && void loadTeam(key.split("\n")), 60_000);
}

/** For tests. */
export function resetTeam(next: Partial<TeamState> = {}) {
  set({ ...EMPTY, ...next });
}

// ── a bot's row ──

export type RowKind = "asks" | "working" | "held" | "idle" | "off";
const RANK: Record<RowKind, number> = { asks: 0, working: 1, held: 2, idle: 3, off: 4 };

export interface TeamRow {
  bot: BotRow;
  kind: RowKind;
  /** The pose of the face. An idle bot whose last work went well has no state. */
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
  /** The viewer's chat with it: its last line and how many of its replies they haven't read. */
  chat: ChatSummary | null;
}

const RUNNING: ReadonlySet<Turn["state"]> = new Set(["queued", "dispatching", "running", "stopping"]);

/**
 * What a bot's row says. `asks` are the viewer's open requests (Needs you); `ownerStopped` is its
 * owner's emergency stop.
 */
/** What a waiting request asks, in the row's few words: a question's own words, else what it is ("Approve the plan?"). */
export function askLine(r: InboxItem["request"]): string {
  const asked = r.kind === "question" ? r.body.split("\n").find((l) => l.trim())?.trim() : null;
  // The bot's own row names it already: "Asks: Run `npm test`", not "Asks: @rollie asks to go ahead: …".
  return `Asks: ${asked || r.title.replace(/^@[\w.-]+ asks to go ahead: /, "")}`;
}

export function teamRow(bot: BotRow, sessions: readonly SessionView[], asks: readonly InboxItem[], now: number, ownerStopped = false, me: string | null = null): TeamRow {
  const base = { bot, activity: null, asleep: false, arg: null, code: false, since: null, until: null, session: null, ask: null, chat: bot.chat ?? null } as const;
  if (bot.estop || ownerStopped || bot.state === "stopped") return { ...base, kind: "off", state: undefined, asleep: true, line: "Stopped", tone: "muted" };
  if (bot.state !== "active") return { ...base, kind: "off", state: undefined, asleep: true, line: "Paused", tone: "muted" };
  const ask = asks.find((i) => i.bot.id === bot.id && i.request.state === "open") ?? null;
  if (ask) {
    const session = sessions.find((s) => s.id === ask.request.session) ?? null;
    return { ...base, kind: "asks", state: "needs_you", line: askLine(ask.request), tone: "accent", session, ask };
  }
  const order = sessions.filter((s) => going(s, bot)).sort((a, b) => weight(a) - weight(b) || byLatest(a, b));
  let busy = bot.busy;
  for (const s of order) {
    const t = activeTurn(s.turns);
    // The aggregate includes waiting turns and turns whose report arrived just before their end.
    if (t) busy--;
    if (t && reported(t)) continue;
    if (s.display === "blocked" || t?.state === "held") {
      const at = t?.resume_at ?? s.held?.resume_at ?? null;
      const soon = at != null && at > now && at - now <= 3600;
      return { ...base, kind: "held", state: "blocked", line: "On hold", tone: "muted", until: soon ? at : null, session: s };
    }
    if (s.display === "needs_you") {
      const open = s.requests.find((r) => r.state === "open");
      const who = open?.for_user ?? s.waiting_for;
      // Only the viewer gets this chat. Their composer can already be asking for a reply
      // while the inbox read that decides which cards to show is still on its way.
      if (s.subject.kind === "chat" && open && (!me || !who || same(who, me))) {
        return { ...base, kind: "asks", state: "needs_you", line: open.kind === "question" ? "Waiting for your reply" : "Needs you", tone: "accent", session: s };
      }
      if (!me || !who || !same(who, me)) return { ...base, kind: "held", state: "needs_you", line: who ? `Waits for @${who}` : "Waits for an answer", tone: "muted", session: s };
      // The viewer has no open request. Only an actual turn can say the bot resumed.
    }
    if (!t || !RUNNING.has(t.state)) continue;
    const since = t.started_at ?? t.created_at;
    const step = s.live?.step ?? null;
    if (t.state === "running" && step?.status === "running") {
      const l = stepLine(step);
      return { ...base, kind: "working", state: "working", activity: activityOf(step), line: l.verb, arg: l.arg || null, code: l.code, tone: "accent", since, session: s };
    }
    if (t.state === "running" && t.reply) return { ...base, kind: "working", state: "thinking", activity: "writing", line: "Writing its answer", tone: "accent", since, session: s };
    if (t.state === "queued") return { ...base, kind: "working", state: "thinking", line: "Queued", tone: "accent", since, session: s };
    const now_ = planOf(s).find((p) => p.status === "in_progress");
    return { ...base, kind: "working", state: "thinking", line: t.state === "stopping" ? "Stopping" : (now_?.text ?? "Thinking"), tone: "accent", since, session: s };
  }
  if (bot.waiting) {
    const at = bot.waiting.resume_at;
    const soon = at != null && at > now && at - now <= 3600;
    return { ...base, kind: "held", state: "blocked", line: "On hold", tone: "muted", until: soon ? at : null };
  }
  // The summary can arrive first. Only an unfinished turn contributes to the count,
  // but its question can still be open after it ends.
  const waiting = bot.chat?.display === "needs_you" && !order.some((s) => s.id === bot.chat?.id);
  if (waiting && bot.chat?.active) busy--;
  if (busy > 0) return { ...base, kind: "working", state: bot.display === "working" ? "working" : "thinking", line: "Working", tone: "accent" };
  if (waiting) return { ...base, kind: "held", state: "needs_you", line: "Waits for an answer", tone: "muted" };
  if (bot.display === "failed") return { ...base, kind: "idle", state: "failed", line: "Its last work failed", tone: "danger" };
  if (bot.display === "stopped") return { ...base, kind: "idle", state: "stopped", line: "Stopped", tone: "muted" };
  return { ...base, kind: "idle", state: undefined, line: null, tone: "muted" };
}

/** Which of a bot's sessions its row is about: one waiting on someone, then one working, then the rest. */
const weight = (s: SessionView) => (s.display === "needs_you" ? 0 : s.display === "working" || s.display === "thinking" ? 1 : 2);

/**
 * The rows in the section's order: asking you, working, on hold, idle, off; within each, the one
 * the viewer talked with last first (a messenger's roster), then by name.
 */
export function teamRows(s: Pick<TeamState, "bots" | "sessions">, asks: readonly InboxItem[], now: number, stopped: (owner: string) => boolean = () => false, me: string | null = null): TeamRow[] {
  const talked = (r: TeamRow) => r.chat?.last?.at ?? 0;
  return s.bots
    .map((b) => teamRow(b, s.sessions[b.id] ?? [], asks, now, stopped(b.owner), me))
    .sort((a, b) => RANK[a.kind] - RANK[b.kind] || talked(b) - talked(a) || a.bot.display_name.localeCompare(b.bot.display_name) || a.bot.handle.localeCompare(b.bot.handle));
}

/** What a roster row's second line says, and how. */
export interface RosterLine {
  /** `doing`: what it's doing now (the row's own line); `why`: why it can't run; `last`: the chat's last line; `about`: what it does. */
  kind: "doing" | "why" | "last" | "about";
  text: string;
  /** Who said the last line: "You: …" for the viewer's own words, "@rev asked: …" for another bot's. */
  from?: ChatLast["from"];
}

/**
 * A roster row's second line (docs/code/bots.md §10.2): while it works, asks or waits, what it's
 * doing now; one that can't run, why; else the last line of the viewer's chat with it ("You: …" for
 * their own words), or, never written to, what it does.
 */
/** A chat's last line as the roster says it: whose words, then the words. */
export function lastLine(last: ChatLast): string {
  if (last.from === "me") return `You: ${last.text}`;
  if ((last.from === "asked" || last.from === "answered") && last.by) return `@${last.by} ${last.from}: ${last.text}`;
  return last.text;
}

export function rosterLine(r: TeamRow): RosterLine | null {
  if (r.kind !== "idle" && r.kind !== "off" && r.line) return { kind: "doing", text: r.arg ? `${r.line} ${r.arg}` : r.line };
  const why = blockerOf(r.bot, { ownerStopped: r.kind === "off" && !r.bot.estop && r.bot.state === "active", homes: null, decision: null, pauses: false, admin: false });
  if (why) return { kind: "why", text: why.text.replace(/\. It takes no work.*$/, ".") };
  const last = r.chat?.last;
  if (last) return { kind: "last", text: lastLine(last), from: last.from };
  return r.bot.role ? { kind: "about", text: r.bot.role } : null;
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
  const r = teamRow(bot, team.sessions[bot.id] ?? [], inbox.items, Math.floor(Date.now() / 1000), false, inbox.status === "ready" ? team.owners[0] : null);
  return { state: r.state, activity: r.activity, asleep: r.asleep };
}
