/**
 * What a bot's session says on screen, derived and never stored (docs/code/bots.md §2.3): its
 * display state, the "runs on" text and why, its steps in the present or the past tense, the
 * clocks, and what the acknowledgement under a person's comment says. Pure, so the server's
 * `display` and what the page shows between two reads can't disagree.
 */

import { sameHome } from "./bots-api";
import type { ActivityKind, BotRequest, DecidedBy, DisplayState, Halted, Home, HomeOption, LiveStep, PlanItem, SessionLive, SessionSummary, SessionView, StepKind, Subject, Turn, TurnCredential, WorkLog } from "./bots-api";

// ── the seven states ──

export interface StateMeta {
  label: string;
  /** Busy states move and use the accent; the rest are still. */
  busy: boolean;
  /** How it's coloured: the accent (busy or asking), muted, or danger. */
  tone: "accent" | "muted" | "danger";
}

export const STATES: Record<DisplayState, StateMeta> = {
  thinking: { label: "Thinking", busy: true, tone: "accent" },
  working: { label: "Working", busy: true, tone: "accent" },
  needs_you: { label: "Needs you", busy: false, tone: "accent" },
  blocked: { label: "On hold", busy: false, tone: "muted" },
  done: { label: "Done", busy: false, tone: "muted" },
  failed: { label: "Failed", busy: false, tone: "danger" },
  stopped: { label: "Stopped", busy: false, tone: "muted" },
};

/** Whether a session is still going: something a person may watch change. */
export const live = (d: DisplayState) => d !== "done" && d !== "failed" && d !== "stopped";

const ACTIVE: ReadonlySet<Turn["state"]> = new Set(["queued", "dispatching", "running", "waiting", "held", "stopping"]);

const GOING: ReadonlySet<Turn["state"]> = new Set(["queued", "dispatching", "running", "waiting", "stopping"]);

/**
 * Whether a turn is still going for the person watching it. Its report is its last word (§7.6):
 * one that has reported is over, even before the event saying it ended arrives.
 */
export function turnGoing(t: Pick<Turn, "state" | "report">): boolean {
  return GOING.has(t.state) && !reported(t);
}

/** A turn that has said its last word (its report) and is only waiting for its end to be recorded. */
export function reported(t: Pick<Turn, "state" | "report">): boolean {
  return !!t.report && (t.state === "running" || t.state === "waiting");
}

/** The turn that's going on now, if any: the newest one that hasn't ended. */
export function activeTurn(turns: readonly Turn[]): Turn | null {
  let best: Turn | null = null;
  for (const t of turns) if (ACTIVE.has(t.state) && (!best || t.seq > best.seq)) best = t;
  return best;
}

/** The newest turn. */
export function latestTurn(turns: readonly Turn[]): Turn | null {
  let best: Turn | null = null;
  for (const t of turns) if (!best || t.seq > best.seq) best = t;
  return best;
}

/**
 * A session's display state, in §2.3's order: an open request is Needs you; a held turn is
 * Blocked; a running turn whose latest activity is a tool call is Working, and one that has
 * started but is between tools (or hasn't done anything yet) is Thinking; with nothing going on,
 * a last turn that failed is Failed, one that was stopped is Stopped, one that was refused reads as
 * `refusedDisplay` says (Blocked when a person can fix it), and anything else is Done. A turn waiting on
 * its thread's own request is Needs you too, before roll has opened that request's row. A queued or
 * stopping turn is still going: it reads as Thinking.
 */
export function displayState(s: { turns: readonly Turn[]; requests: readonly BotRequest[]; live?: SessionLive | null; logs?: readonly WorkLog[] }): DisplayState {
  if (s.requests.some((r) => r.state === "open")) return "needs_you";
  const active = activeTurn(s.turns);
  if (active) {
    if (active.state === "held") return "blocked";
    if (active.state === "waiting") return "needs_you";
    const last = s.live ? s.live.step : logOf(s, active.id)?.steps.at(-1);
    if (active.state === "running" && last?.status === "running") return "working";
    return "thinking";
  }
  const latest = latestTurn(s.turns);
  if (latest?.state === "refused") return refusedDisplay(latest.reason);
  if (latest?.state === "stopped") return "stopped";
  return latest?.state === "failed" ? "failed" : "done";
}

/** Refusals a person can fix (its `reason_text` says who and how): the session reads Blocked. */
export const FIXABLE_REFUSALS: ReadonlySet<string> = new Set(["asker_no_plan", "no_access", "no_endpoint", "no_pool", "no_home", "estop", "cap"]);
/** Refusals a person decided: the session reads Stopped. */
const DECIDED_REFUSALS: ReadonlySet<string> = new Set(["declined", "bot_stopped", "personal_bots_off"]);

/** A refused turn's display (the server's `display_of`): Blocked when fixable, Stopped when decided, else Failed. */
export function refusedDisplay(reason: string | null | undefined): DisplayState {
  if (reason && FIXABLE_REFUSALS.has(reason)) return "blocked";
  if (reason && DECIDED_REFUSALS.has(reason)) return "stopped";
  return "failed";
}

/** A turn's own work log (`Session.logs`, newest first), if it ran and is among the latest ten. */
export const logOf = (s: { logs?: readonly WorkLog[] }, turn: string): WorkLog | undefined => s.logs?.find((l) => l.turn === turn);

/**
 * A turn's steps, oldest first: its own work log, else, for the turn under way, the live step
 * `Session.live` carries. `turn` absent: the latest turn's.
 */
export function stepsOf(s: { turns: readonly Turn[]; live?: SessionLive | null; logs?: readonly WorkLog[] }, turn?: string | null): LiveStep[] {
  const id = turn ?? latestTurn(s.turns)?.id;
  const log = id ? logOf(s, id) : undefined;
  if (log) return log.steps;
  return s.live?.step && id === activeTurn(s.turns)?.id ? [s.live.step] : [];
}
/** Every step of the session's logged turns, oldest first: what it changed, ran and tested across them. */
export function sessionSteps(s: { turns: readonly Turn[]; live?: SessionLive | null; logs?: readonly WorkLog[] }): LiveStep[] {
  const out = [...(s.logs ?? [])].reverse().flatMap((l) => l.steps);
  const now = s.live?.step;
  return now && !out.some((x) => x.id === now.id) ? [...out, now] : out;
}
/** The plan as the agent last wrote it: the live turn's, else the newest work log's that has one (a carry-on may write none). */
export function planOf(s: { live?: SessionLive | null; logs?: readonly WorkLog[] }): PlanItem[] {
  return s.live?.plan.length ? s.live.plan : (s.logs?.find((l) => l.plan.length)?.plan ?? []);
}

/** What the state's word should say for this turn, where the word alone is too little. */
export function stateWord(display: DisplayState, turn: Turn | null): string {
  if (turn?.state === "queued") return "Queued";
  if (turn?.state === "stopping") return "Stopping";
  return STATES[display].label;
}

// ── runs on ──

const PROVIDERS: Record<string, string> = { claude: "Claude", codex: "ChatGPT", gemini: "Gemini" };
/** A provider as its plan is called: Claude, ChatGPT. */
export const providerName = (p: string) => PROVIDERS[p] ?? (p ? p[0].toUpperCase() + p.slice(1) : "");

/** A model as people say it: `claude-opus-5-5` → "Opus 5.5"; anything else as it is. */
export function modelName(id: string | null, provider: string): string {
  if (!id) return `${providerName(provider)}'s default`;
  const m = /^claude-([a-z]+)-(\d+)-(\d+)$/.exec(id);
  if (m) return `${m[1][0].toUpperCase()}${m[1].slice(1)} ${m[2]}.${m[3]}`;
  const g = /^gpt-(.+)$/.exec(id);
  return g ? `GPT-${g[1]}` : id;
}

/**
 * A bot's model by the name its computer gives it ("Fake 1", "Opus 5.5"): the model its home's
 * provider lists, else one any home lists, else `modelName`'s guess from the id. Left on the
 * provider's default, that default's name.
 */
export function modelLabel(b: { model: string | null; provider: string; home: Home }, homes?: readonly HomeOption[] | null): string {
  const own = homes?.find((h) => sameHome(h.home, b.home));
  const providers = [own, ...(homes ?? [])].flatMap((h) => h?.providers.filter((p) => p.id === b.provider) ?? []);
  for (const p of providers) {
    const m = b.model ? p.models.find((x) => x.id === b.model) : (p.models.find((x) => x.default) ?? null);
    if (m?.name) return m.name;
  }
  return modelName(b.model, b.provider);
}

/** Where a turn ran: "@ana's Mac", "its own sandbox". */
export function homeText(home: Home | null): string | null {
  if (!home) return null;
  return home.label || (home.kind === "sandbox" ? "a private sandbox" : "a machine");
}

/**
 * The "runs on" chip's text (§10.2.6): which credential paid and where it ran. A non-admin is
 * never told which pool account served a turn; roll doesn't know that either.
 */
export function runsOn(credential: TurnCredential | null, home: Home | null): string {
  if (!credential) return "not started yet";
  const where = homeText(home);
  switch (credential.mode) {
    case null:
      return "nothing set for unattended work";
    case "pool":
      return "runs on the org's pool";
    case "gateway":
      return `runs on the model gateway${where ? ` · ${where}` : ""}`;
    case "owner_plan":
    case "asker_plan": {
      const plan = `${credential.plan_of ? `@${credential.plan_of}'s` : article(providerName(credential.provider))} ${providerName(credential.provider)} plan`;
      return `runs on ${plan}${where ? ` · ${where}` : ""}`;
    }
    case "endpoint":
      return `runs on key '${keyName(credential)}'${credential.decided_by === "pool.when_limited" ? " (the pool was limited)" : ""}`;
  }
}

/** A key's name from its credential's label, which the server words "the key 'acme-anthropic'". */
export const keyName = (c: Pick<TurnCredential, "label" | "endpoint_id">) => /^the key '(.*)'$/.exec(c.label)?.[1] ?? (c.label || c.endpoint_id || "a key");

/**
 * Why that credential (§3.4), from `decided_by`, for the chip's hover card: the setting and where
 * it's changed, or the person who chose it for this turn.
 */
export function decidedBy(d: DecidedBy, ctx: { handle: string; org: boolean; requests?: readonly BotRequest[] }): { why: string; where: string | null } {
  const owner = ctx.org ? "The org's" : "Its owner's";
  switch (d) {
    case "owner.default_credential":
      return { why: `${owner} default for bots`, where: "Settings → Bots → How bots pay" };
    case "owner.unattended":
      return { why: "No one was waiting for this, so the setting for unattended work chose", where: "Settings → Bots → When no one is waiting" };
    case "bot.credential":
      return { why: `@${ctx.handle}'s own setting`, where: `@${ctx.handle} → Settings → How it pays` };
    case "bot.teammates":
      return { why: `@${ctx.handle}'s person chose this for teammates' asks`, where: `@${ctx.handle} → Settings → When teammates ask` };
    case "pool.when_limited":
      return { why: "The pool was limited, so the org's fallback key ran it", where: "Settings → Bots → Pool" };
    default: {
      const id = d.slice("request:".length);
      const by = ctx.requests?.find((r) => r.id === id)?.answered_by;
      return { why: by ? `@${by} chose this for this turn` : "A person chose this for this turn", where: null };
    }
  }
}

// ── steps ──

interface Tense {
  present: string;
  past: string;
  /** "file" or "commit": how a count reads. */
  unit?: string;
}

/** Each kind of step as a verb, both tenses. A running step says the present, a finished one the past. */
export const VERBS: Record<StepKind, Tense> = {
  read: { present: "Reading", past: "Read", unit: "file" },
  search: { present: "Searching", past: "Searched" },
  edit: { present: "Editing", past: "Edited", unit: "file" },
  command: { present: "Running", past: "Ran" },
  test: { present: "Running", past: "Ran" },
  push: { present: "Pushing to", past: "Pushed to" },
  comment: { present: "Writing", past: "Wrote" },
  review: { present: "Reviewing", past: "Reviewed" },
  web: { present: "Reading", past: "Read" },
  roll: { present: "Using", past: "Used" },
  other: { present: "Working on", past: "Worked on" },
  think: { present: "Thinking", past: "Thought" },
  said: { present: "", past: "" },
};

/** A work log's note (what it thought or said between steps), not a step it took. */
export const isNote = (s: Pick<LiveStep, "kind">) => s.kind === "think" || s.kind === "said";
/** A turn's steps without its notes: what it did. */
export const toolSteps = <T extends Pick<LiveStep, "kind">>(steps: readonly T[]): T[] => steps.filter((s) => !isNote(s));

/** roll's own tools whose line isn't their verb and noun as they're named (`ask_bot` is "Asked"). */
const ROLL_TOOLS: Record<string, [present: string, past: string]> = {
  search: ["Searching", "Searched"],
  fetch: ["Reading", "Read"],
  search_code: ["Searching code for", "Searched code for"],
  read_file: ["Reading", "Read"],
  list_tree: ["Listing files", "Listed files"],
  log: ["Reading the history", "Read the history"],
  blame: ["Reading the blame of", "Read the blame of"],
  create_change: ["Opening a change", "Opened a change"],
  get_change: ["Reading change", "Read change"],
  land: ["Landing", "Landed"],
  claim_work: ["Claiming an issue", "Claimed an issue"],
  list_work: ["Listing issues", "Listed issues"],
  create_work: ["Opening an issue", "Opened an issue"],
  update_work: ["Updating issue", "Updated issue"],
  delegate_work: ["Handing off issue", "Handed off issue"],
  set_work_blockers: ["Setting what blocks issue", "Set what blocks issue"],
  update_work_plan: ["Updating the plan of issue", "Updated the plan of issue"],
  comment: ["Commenting", "Commented"],
  comment_change: ["Commenting on change", "Commented on change"],
  comment_work: ["Commenting on issue", "Commented on issue"],
  mentionable: ["Looking up who to mention", "Looked up who to mention"],
  bot_session: ["Reading the work of", "Read the work of"],
  ask_bot: ["Asking", "Asked"],
  bot_chat: ["Reading its chat with", "Read its chat with"],
  chat_bot: ["Messaging", "Messaged"],
  message_bot: ["Messaging", "Messaged"],
  stop_bot_session: ["Stopping the work of", "Stopped the work of"],
  remember: ["Noting something to remember", "Noted something to remember"],
  message_teammate: ["Messaging", "Messaged"],
  teammate_replies: ["Reading its teammates' replies", "Read its teammates' replies"],
  make_bot: ["Making a bot", "Made a bot"],
  change_bot: ["Changing", "Changed"],
  delete_bot: ["Deleting", "Deleted"],
  set_bot_access: ["Setting the access of", "Set the access of"],
  get_bot_access: ["Checking repository access for", "Checked repository access for"],
  list_agent_sandboxes: ["Checking sandboxes", "Checked sandboxes"],
  get_agent_sandbox_usage: ["Checking sandbox usage", "Checked sandbox usage"],
  create_agent_sandbox: ["Requesting a new sandbox", "Requested a new sandbox"],
  start_agent_sandbox: ["Requesting a sandbox start", "Requested a sandbox start"],
  stop_agent_sandbox: ["Requesting a sandbox stop", "Requested a sandbox stop"],
  resize_agent_sandbox_disk: ["Requesting a disk change", "Requested a disk change"],
  update_agent_sandbox: ["Requesting an image update", "Requested an image update"],
  delete_agent_sandbox: ["Requesting sandbox deletion", "Requested sandbox deletion"],
  run_agent_sandbox_command: ["Running a command on a sandbox", "Ran a command on a sandbox"],
  read_agent_sandbox_run: ["Reading a sandbox's output", "Read a sandbox's output"],
  list_agent_sandbox_runs: ["Checking a sandbox's commands", "Checked a sandbox's commands"],
  stop_agent_sandbox_run: ["Stopping a sandbox's command", "Stopped a sandbox's command"],
  set_bot_instructions: ["Writing the instructions of", "Wrote the instructions of"],
  pause_bot: ["Pausing", "Paused"],
  resume_bot: ["Resuming", "Resumed"],
  make_routine: ["Making a routine", "Made a routine"],
  review: ["Reviewing change", "Reviewed change"],
  request_review: ["Asking for a review of change", "Asked for a review of change"],
  enqueue_change: ["Queueing change", "Queued change"],
  report_check: ["Reporting a check on change", "Reported a check on change"],
  create_repo: ["Making a repo", "Made a repo"],
  read_ci_log: ["Reading the CI log of run", "Read the CI log of run"],
  get_ci_run: ["Reading CI run", "Read CI run"],
  list_ci_runs: ["Listing CI runs", "Listed CI runs"],
};

/** A roll tool's verb, when its name starts with one: `list_repos` is "Listed repos". */
const ROLL_VERBS: Record<string, [present: string, past: string]> = {
  list: ["Listing", "Listed"],
  get: ["Reading", "Read"],
  read: ["Reading", "Read"],
  create: ["Creating", "Created"],
  make: ["Making", "Made"],
  update: ["Updating", "Updated"],
  change: ["Changing", "Changed"],
  set: ["Setting", "Set"],
  delete: ["Deleting", "Deleted"],
  remove: ["Removing", "Removed"],
  start: ["Starting", "Started"],
  stop: ["Stopping", "Stopped"],
  cancel: ["Cancelling", "Cancelled"],
  rerun: ["Rerunning", "Reran"],
  close: ["Closing", "Closed"],
  revise: ["Revising", "Revised"],
  apply: ["Applying", "Applied"],
  resolve: ["Resolving", "Resolved"],
  reopen: ["Reopening", "Reopened"],
  request: ["Requesting", "Requested"],
  send: ["Sending", "Sent"],
  publish: ["Publishing", "Published"],
  save: ["Saving", "Saved"],
  run: ["Running", "Ran"],
  test: ["Testing", "Tested"],
  interrupt: ["Interrupting", "Interrupted"],
  respond: ["Answering", "Answered"],
  release: ["Releasing", "Released"],
  claim: ["Claiming", "Claimed"],
  compare: ["Comparing", "Compared"],
};

/**
 * A step of roll's own tools as a line (its `arg` is the tool, then what it was about: `get_change
 * #12`, `ask_bot @rev`, `list_changes in acme/web`): "Read change #12", "Asked @rev", "Listed
 * changes in acme/web". A tool it doesn't know reads "Used" and its name in words.
 */
export function rollLine(arg: string, running: boolean): string {
  const [tool = "", ...rest] = arg.trim().split(/\s+/);
  const about = rest.join(" ");
  const words = tool.split("_").filter(Boolean);
  const pair = ROLL_TOOLS[tool] ?? (ROLL_VERBS[words[0]] && words.length > 1 ? ([`${ROLL_VERBS[words[0]][0]} ${words.slice(1).join(" ")}`, `${ROLL_VERBS[words[0]][1]} ${words.slice(1).join(" ")}`] as const) : null);
  const said = pair ? pair[running ? 0 : 1] : `${running ? "Using" : "Used"} ${words.join(" ") || "a roll tool"}`;
  return about ? `${said} ${about}` : said;
}

const plural = (n: number, unit: string) => `${n} ${unit}${n === 1 ? "" : "s"}`;

/**
 * One step as a line: its verb in the tense its status calls for, what it acted on (a count, or
 * the argument), and what it came to. "Read 12 files", "Running `pnpm test`", "Ran `pnpm test`"
 * with "2 failed".
 */
export function stepLine(s: Pick<LiveStep, "kind" | "arg" | "count" | "result" | "status">): { verb: string; arg: string; code: boolean; result: string | null } {
  if (s.kind === "roll") return { verb: rollLine(s.arg, s.status === "running"), arg: "", code: false, result: s.status === "running" ? null : s.result };
  if (isNote(s)) return { verb: s.status === "running" ? VERBS[s.kind].present : VERBS[s.kind].past, arg: s.arg, code: false, result: null };
  const v = VERBS[s.kind] ?? VERBS.other;
  const verb = s.status === "running" ? v.present : v.past;
  const counted = v.unit && s.count && s.count > 1;
  return {
    verb,
    arg: counted ? plural(s.count!, v.unit!) : bareArg(s.kind, s.arg),
    code: !counted && (s.kind === "command" || s.kind === "test" || s.kind === "push"),
    result: s.status === "running" ? null : s.result,
  };
}

/** Words a tool's title starts with that the verb already says, by kind: "Read src/lib.rs", "Search \"parse(\"". */
const SAID: Partial<Record<StepKind, RegExp>> = {
  read: /^(read|reading|view|viewing|open|opening)\s+/i,
  search: /^(search|searching|searched|grep|find|glob)\s+/i,
  edit: /^(edit|editing|edited|write|writing|update|updating)\s+/i,
  command: /^(run|running|ran|bash|shell)\s*:?\s+/i,
  test: /^(run|running|ran)\s+/i,
  web: /^(fetch|fetching|read|reading|open|opening)\s+/i,
  review: /^(review|reviewing)\s+/i,
};

/** A step's argument without the verb its row already says: a tool's title often starts with it. */
function bareArg(kind: StepKind, arg: string): string {
  const bare = SAID[kind] ? arg.replace(SAID[kind]!, "") : arg;
  return bare.trim() ? bare : arg;
}

/** A subject in one short line: "rollhq/clsx#8 · Fix the parser", or a chat's title. */
export function subjectLine(s: Pick<Subject, "kind" | "repo" | "number" | "title">): string {
  const title = s.title.trim() || (s.kind === "chat" ? "Chat" : "Untitled");
  return s.repo && s.number !== null ? `${s.repo}#${s.number} · ${title}` : title;
}

/** The plan's progress: how many items are done, of how many, and the one in progress. */
export function planProgress(plan: PlanItem[]): { done: number; total: number; current: number | null } {
  const counted = plan.filter((p) => p.status !== "cancelled");
  const current = plan.findIndex((p) => p.status === "in_progress");
  return { done: counted.filter((p) => p.status === "completed").length, total: counted.length, current: current < 0 ? null : current };
}

// ── time ──

/** Elapsed time on a running clock: `0:05`, `4:12`, `1:02:09`. */
export function clock(seconds: number): string {
  const s = Math.max(0, Math.floor(seconds));
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const ss = String(s % 60).padStart(2, "0");
  return h ? `${h}:${String(m).padStart(2, "0")}:${ss}` : `${m}:${ss}`;
}

/** A finished duration in words: `38s`, `4m 12s`, `1h 4m`. */
export function duration(seconds: number): string {
  const s = Math.max(0, Math.round(seconds));
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  if (m < 60) return s % 60 ? `${m}m ${s % 60}s` : `${m}m`;
  const h = Math.floor(m / 60);
  return m % 60 ? `${h}h ${m % 60}m` : `${h}h`;
}

/** T3's fold over a finished turn's work, above its answer: "Worked for 4m 12s"; a stopped one "Stopped after 12s". */
export function workedLine(turn: Pick<Turn, "state" | "started_at" | "ended_at" | "created_at">): string {
  const took = turn.ended_at != null ? duration(turn.ended_at - (turn.started_at ?? turn.created_at)) : null;
  if (turn.state === "stopped") return took ? `Stopped after ${took}` : "Stopped";
  return took ? `Worked for ${took}` : "Worked";
}

/** A finished turn folded to one line: "12 steps · 4m 12s" (its notes aren't steps). */
export function foldLine(turn: Pick<Turn, "started_at" | "ended_at" | "created_at">, all: readonly Pick<LiveStep, "kind">[]): string {
  const steps = toolSteps(all).length;
  const took = turn.ended_at != null ? duration(turn.ended_at - (turn.started_at ?? turn.created_at)) : null;
  return [steps ? plural(steps, "step") : "No steps", took].filter(Boolean).join(" · ");
}

// ── the acknowledgement and who it waits for ──

/**
 * What the row under a person's comment says once a bot took it (§10.2.5): "on it", "asking @ana"
 * while a personal bot's person decides whose plan it runs on, "queued", why it's on hold, or that
 * it didn't run.
 */
export function ackText(session: Pick<SessionView, "turns" | "requests" | "display"> | null): string {
  if (!session) return "on it";
  // Waiting on a person, for consent to their plan or for an answer: it says who.
  const asking = session.requests.find((r) => r.state === "open" && r.for_user);
  if (asking) return `asking @${asking.for_user}`;
  if (session.requests.some((r) => r.state === "open")) return "has a question";
  const turn = activeTurn(session.turns) ?? latestTurn(session.turns);
  if (!turn) return "on it";
  if (turn.state === "queued") return "queued";
  // Its thread's own question, before its request is in: it waits for an answer, it isn't working.
  if (turn.state === "waiting") return "has a question";
  const why = turnWhy(turn, "");
  if (turn.state === "held") return why && why.text !== "It waits." ? `on hold: ${lowerFirst(why.text)}` : "on hold";
  if (turn.state === "refused") return why ? `didn't run: ${lowerFirst(why.text)}` : "didn't run";
  if (turn.state === "stopped") return "stopped";
  if (turn.state === "failed") return "failed";
  if (turn.state === "done") return "done";
  return "on it";
}

const lowerFirst = (s: string) => (/^[A-Z][a-z]/.test(s) ? s[0].toLowerCase() + s.slice(1) : s);
// The sentence's first word gets a capital, except the name: roll is lowercase wherever it's written.
const upperFirst = (s: string) => (s && !/^roll\b/.test(s) ? s[0].toUpperCase() + s.slice(1) : s);

// ── why a turn holds, didn't run or stopped ──

/** Words for a reason the server gave no text for (its own words come first). */
const REASON: Record<string, (handle: string) => string> = {
  paused: (h) => `@${h} is paused. It picks this up when it's resumed.`,
  plan_busy: () => "Its plan already has two bot sessions running. It starts when one of them ends.",
  plan_paced: () => "Its plan is near its limit, and work no one is waiting for pauses at 80% of it.",
  plan_limit: (h) => `@${h} reached its plan's limit.`,
  pool_limited: () => "Every account in the org's pool is limited.",
  pool_busy: () => "The org's pool is running as many turns as it takes at once.",
  blocked_by: () => "It waits for the issues before it to be done.",
  budget: (h) => `@${h} has used its budget for this month.`,
  cap: (h) => `@${h} has taken 50 turns on this today. It picks up tomorrow, or when you ask.`,
  turn_minutes: () => "Stopped at its time limit. Say 'continue' to go on.",
  estop: () => "Bots are stopped here: an emergency stop is on.",
  bot_stopped: (h) => `@${h} is stopped.`,
  home_offline: (h) => `@${h}'s home is offline. It starts when it's back.`,
  home_starting: (h) => `Starting @${h}'s sandbox. The turn starts once it's up.`,
  no_unattended: () => "Nothing is set to pay for work no one is waiting for. An admin can set it in Settings → Bots.",
  no_repo: () => "The repo this was about is gone.",
  no_access: (h) => `@${h} can't work in this repo.`,
  no_home: (h) => `@${h} has no home to run on.`,
  declined: () => "The plan's owner said no.",
  asker_no_plan: () => "You haven't said which plan pays for your asks.",
  personal_bots_off: () => "Personal bots are off here.",
  home_refused: () => "Its home wouldn't take the work.",
  clone_failed: () => "It couldn't check out the repo.",
  agent_no_checkout: (h) => `@${h}'s agent gets no checkout from roll. Claude Code and Codex do.`,
  no_report: () => "It ended without saying what it did.",
  reported_failure: () => "It reported that it couldn't finish.",
  needs_input: () => "It needs an answer to go on.",
  bot_deleted: (h) => `@${h} was deleted.`,
};

/** "a" or "an" before a name: "an Echo plan", "a Claude plan". */
export const article = (name: string) => (/^[aeiou]/i.test(name) ? "an" : "a");

export interface Why {
  /** One or two plain sentences. */
  text: string;
  /** A held turn's: when it looks again. */
  resume_at: number | null;
  /** Held on its budget: offer "Raise the budget". */
  raise: boolean;
  /** Refused because its asker has no plan for the owner's bots: offer "Set it up". */
  plan: boolean;
  /** What it does at `resume_at`: a plan's limit "carries on", anything else "starts again". */
  verb: "starts again" | "carries on" | "tries again";
}

/** A plan's limit (`plan_limit`, `pool_limited`) in the bot's name, from the server's first-person words. */
function limitText(t: Pick<Turn, "state" | "reason" | "reason_text">, handle: string): string {
  const said = t.reason_text ?? "";
  const plan = /I hit (.+?) plan's limit/.exec(said)?.[1];
  const what = t.reason === "pool_limited" || !plan ? "Every account in the org's pool is limited" : `@${handle} reached ${plan.replace(/^the /, "its ")} plan's limit`;
  const unknown = /didn't say when/.test(said) ? ", and it didn't say when that resets" : "";
  if (t.state === "held") return `${what}${unknown}.`;
  return `${what}${unknown}. It carries on ${unknown ? "in an hour" : "when that resets"}.`;
}

/**
 * Why a turn holds, was refused, failed or stopped, in plain words: the server's own (`reason_text`,
 * without the tracking comment's "Can't start:" or "Failed:", and without a held turn's "until …:",
 * which `resume_at` says in the viewer's own clock: the server's words never carry a time), else a
 * sentence for its `reason`. A plan's limit is said in the bot's name ("@rev reached @ana's Claude
 * plan's limit."), not the bot's first person. A turn held on its budget offers raising it: it
 * looks again at once when the budget is edited (and every ten minutes); no request is opened.
 */
export function turnWhy(t: Pick<Turn, "state" | "reason" | "reason_text" | "resume_at">, handle: string): Why | null {
  if (t.state !== "held" && t.state !== "refused" && t.state !== "failed" && t.state !== "stopped") return null;
  const held = t.state === "held";
  const limit = t.reason === "plan_limit" || t.reason === "pool_limited";
  let text = (t.reason_text ?? "").trim().replace(/^(Can't start|Failed):\s*/i, "");
  if (held && t.resume_at != null) text = text.replace(/^(until [^:]*|for an hour):\s*/i, "");
  if (limit && /I hit|pool is limited|every account/i.test(text)) text = limitText(t, handle);
  const raise = held && t.reason === "budget";
  // The button says it; the server's sentence names where.
  if (raise) text = text.replace(/\s*An admin can raise it in [^.]*\.$/, "");
  // Its link (the tracking comment's markdown) is ours to draw: "Set it up" goes to the You tab.
  const plan = t.reason === "asker_no_plan";
  if (plan) text = text.replace(/\s*\*\*Set it up\*\*[^.]*$/, ".").replace(/\.\.$/, ".");
  text = text.replace(/\*\*([^*]+)\*\*/g, "$1");
  if (!text) text = REASON[t.reason ?? ""]?.(handle) ?? "";
  if (!text && held) text = "It waits.";
  if (!text) return null;
  const verb = limit ? (/didn't say when/.test(t.reason_text ?? "") ? "tries again" : "carries on") : "starts again";
  return { text: upperFirst(text), resume_at: held ? t.resume_at : null, raise, plan, verb };
}

/** A held hold's words from `Bot.waiting` or `SessionSummary.held`, as `turnWhy` says a held turn's. */
export function heldWhy(h: { reason: string; text: string; resume_at: number | null }, handle: string): Why | null {
  return turnWhy({ state: "held", reason: h.reason, reason_text: h.text, resume_at: h.resume_at }, handle);
}

/** Why a session's newest turn didn't run or didn't finish (`SessionSummary.halted`), as `turnWhy` says that turn's. */
export function haltedWhy(h: Halted, handle: string): Why | null {
  return turnWhy({ state: h.state, reason: h.reason, reason_text: h.text || null, resume_at: null }, handle);
}

/**
 * A session's row, after where it is: what it waits on, or why it didn't run or finish, in a few
 * words ("on hold: @rev is paused", "didn't run: you haven't said which plan pays for your
 * asks"), or how it ended. The reason comes first so a narrow row truncates the rest.
 */
export function sessionLine(s: Pick<SessionSummary, "handle" | "display" | "waiting_for" | "held" | "halted">, now: number): string | null {
  if (s.waiting_for) return `waiting for @${s.waiting_for}`;
  const held = s.held ? heldWhy(s.held, s.handle) : null;
  if (s.held) return held ? `on hold: ${lowerFirst(held.text).replace(/\.$/, "")}${againLine(held, now).replace(/^ It /, ", ").replace(/\.$/, "")}` : "on hold";
  // A turn stopped while it was held keeps its hold's words ("…is offline"): only a stop's own words say why it stopped.
  const said = s.halted && (s.halted.state !== "stopped" || /^Stopped/.test(s.halted.text));
  const halted = s.halted && said ? haltedWhy(s.halted, s.handle) : null;
  if (s.halted) {
    const word = s.halted.state === "refused" ? "didn't run" : s.halted.state === "failed" ? (LIMITS.has(s.halted.reason ?? "") ? "paused at the limit" : "failed") : "stopped";
    if (!halted) return word;
    const why = lowerFirst(halted.text).replace(/\.$/, "");
    // "Stopped by @ada. Nothing was pushed." says its own word.
    return /^stopped\b/.test(why) ? why : `${word}: ${why}`;
  }
  return s.display === "stopped" || s.display === "failed" ? s.display : null;
}

const LIMITS: ReadonlySet<string> = new Set(["plan_limit", "pool_limited"]);

/** A turn that stopped at a plan's limit: not a failure to worry about, it carries on when the limit resets. */
export const hitLimit = (t: Pick<Turn, "reason">) => !!t.reason && LIMITS.has(t.reason);

/** The turn roll starts once a plan's limit resets, or once a person said yes to a parked step: its message is roll's instruction to the bot, not a person's words. */
export const carriesOn = (t: Pick<Turn, "origin">) => t.origin === "carry_on";

/** Who said yes to a parked step (§5.14, "Parked steps"), from roll's words that start the carry-on. */
const yesOf = (message: string) => /^@(\S+) approved what you were waiting for/.exec(message)?.[1] ?? null;

/** How a carry-on turn reads where a person's message would be. */
export function carryOnLine(t: Pick<Turn, "started_at" | "message">): string {
  const yes = yesOf(t.message);
  if (yes) return t.started_at == null ? `@${yes} said yes: it carries on` : `It carried on after @${yes}'s yes`;
  return t.started_at == null ? "It carries on once the limit resets" : "It carried on once the limit reset";
}

/** What a card asks, without the "@rev asks to: " or "@rev wants to " it leads with. */
export const cardWhat = (title: string) => title.replace(/^@\S+ (asks to: |wants to )/, "");

/** A turn that ended parked (§5.14, "Parked steps"): its cards still waiting on a yes, oldest first. */
export const parkedCards = (t: Pick<Turn, "id" | "state" | "reason">, requests: readonly BotRequest[]) =>
  t.state === "done" && t.reason === "parked" ? requests.filter((r) => r.turn === t.id && r.state === "open") : [];

/** "at 14:05" in the viewer's own time; another day, "Mon 14:05"; further, "Dec 14". */
export function clockAt(at: number, now: number): string {
  const d = new Date(at * 1000);
  const time = d.toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit" });
  if (new Date(now * 1000).toDateString() === d.toDateString()) return `at ${time}`;
  if (at - now < 6 * 86_400) return `${d.toLocaleDateString(undefined, { weekday: "short" })} ${time}`;
  return d.toLocaleDateString(undefined, { month: "short", day: "numeric" });
}

/** "starts again at 14:05" in the viewer's own time; another day, "starts again Mon 14:05". */
export function startsAgain(at: number, now: number, verb: Why["verb"] = "starts again"): string {
  return `${verb} ${clockAt(at, now)}`;
}

/** The sentence after a hold's words, " It carries on at 14:05.", or "" when it isn't waiting for a time. */
export function againLine(why: Pick<Why, "resume_at" | "verb"> | null, now: number): string {
  return why?.resume_at != null && why.resume_at > now ? ` It ${startsAgain(why.resume_at, now, why.verb)}.` : "";
}

/** A bot's monthly budget on a key when none is set (the server's `KEY_MONTHLY_USD`). */
export const KEY_MONTHLY_USD = 50;

/**
 * What a bot may spend a month: its own budget, or $50 when it has none and runs on a key. A
 * budget only counts turns on a key (a plan costs nothing per turn), so a bot that runs only on
 * plans has none to show.
 */
export function budgetOf(b: { budget: { monthly_usd: number | null }; usd_month?: number | null }, onKey: boolean): { usd: number; fallback: boolean } | null {
  if (b.budget.monthly_usd != null) return { usd: b.budget.monthly_usd, fallback: false };
  if (onKey || (b.usd_month ?? 0) > 0) return { usd: KEY_MONTHLY_USD, fallback: true };
  return null;
}

/** Where a bot's budget is set: its page's Settings. */
export const budgetHref = (owner: string, handle: string) => `/dashboard/bots/${encodeURIComponent(owner)}/${encodeURIComponent(handle)}?settings=advanced`;


/**
 * Whether words alone answer `r`: a request without choices, or with them (the words reach the bot),
 * except where a choice must be made: whose plan pays (a credential request), or whether the
 * provider may go ahead (an approval; words go with the choice as a note back to the bot).
 */
export const wordsAnswer = (r: Pick<BotRequest, "kind" | "options">): boolean => r.options.length === 0 || (r.kind !== "credential" && r.kind !== "approval");

/** The placeholder of a request's words box. Several of the provider's questions at once are answered in words, each. */
export const wordsPlaceholder = (r: Pick<BotRequest, "kind" | "options" | "thread_request">, handle: string): string =>
  r.options.length === 0
    ? r.thread_request && r.kind === "question"
      ? `Answer @${handle}: each question, in order`
      : `Answer @${handle}`
    : wordsAnswer(r)
      ? "Or answer in words (a choice takes them as a note)"
      : "A note to go with your choice";

/** What an approval asks to do, read from its body (the server writes the provider's title, its command fenced, its files listed, then "Why: …"). */
export interface ApprovalAsk {
  /** The provider's own title: "Run `pnpm test`", "Edit src/index.ts". */
  what: string;
  command: string | null;
  files: string[];
  why: string | null;
}
export function approvalOf(r: Pick<BotRequest, "kind" | "title" | "body">): ApprovalAsk | null {
  if (r.kind !== "approval") return null;
  const fence = /^(`{3,})\n([\s\S]*?)\n\1$/m.exec(r.body);
  const rest = fence ? r.body.replace(fence[0], "") : r.body;
  const files = [...rest.matchAll(/^- (.+)$/gm)].map((m) => m[1]);
  const why = /^Why: (.+)$/m.exec(rest)?.[1] ?? null;
  const first = r.body.split("\n")[0]?.trim() ?? "";
  const what = first && !first.startsWith("```") && !first.startsWith("- ") && !first.startsWith("Why: ") ? first : r.title.replace(/^@\S+ asks to go ahead:\s*/, "");
  return { what, command: fence?.[2] ?? null, files, why };
}

/**
 * Whether the viewer is who a request waits for: the person it names, or, when it names nobody,
 * anyone who can write to the subject.
 */
export function answersRequest(r: Pick<BotRequest, "for_user" | "state">, viewer: { handle: string | null; writer: boolean }): boolean {
  if (r.state !== "open") return false;
  if (r.for_user) return !!viewer.handle && r.for_user.toLowerCase() === viewer.handle.toLowerCase();
  return viewer.writer;
}

/**
 * The handles a comment mentions, as `bots::mentions` reads them (§5.2): `@handle` and
 * `@owner/handle`, not inside code, a quote or a link, and not an email address.
 */
export function mentions(body: string): string[] {
  const text = body
    .replace(/```[\s\S]*?(```|$)/g, " ")
    .replace(/`[^`\n]*`/g, " ")
    .replace(/^\s*>.*$/gm, " ")
    .replace(/\[[^\]]*\]\([^)]*\)/g, " ")
    .replace(/https?:\/\/\S+/g, " ");
  const out: string[] = [];
  for (const m of text.matchAll(/(^|[^\w@/.])@([a-z0-9][a-z0-9-]{0,38}(?:\/[a-z0-9][a-z0-9-]{0,38})?)(?![\w-])/gi)) {
    const name = m[2].toLowerCase();
    if (!out.includes(name)) out.push(name);
  }
  return out;
}

// ── a bot's profile ──

/** What an activity row counts as in the calendar, by its `kind`: a pull request it opened, a review, a landing (a comment counts as none). */
export function activityKind(kind: ActivityKind): "changes" | "reviews" | "landings" | null {
  return kind === "change" ? "changes" : kind === "review" ? "reviews" : kind === "landed" ? "landings" : null;
}

/**
 * A profile's calendar from its activity: the last `days` days up to today (UTC), each counting
 * the pull requests the bot opened, its reviews and its landings, in a person's calendar's shape
 * (a bot's landings are its own, so none count as "by an agent").
 */
export function activityDays(activity: readonly { kind: ActivityKind; at: number }[], now: number, days = 365): { day: number; landings: number; agents: number; changes: number; reviews: number }[] {
  const today = Math.floor(now / 86400);
  const first = today - days + 1;
  const out = Array.from({ length: days }, (_, i) => ({ day: first + i, landings: 0, agents: 0, changes: 0, reviews: 0 }));
  for (const a of activity) {
    const kind = activityKind(a.kind);
    const i = Math.floor(a.at / 86400) - first;
    if (kind && i >= 0 && i < out.length) out[i][kind] += 1;
  }
  return out;
}

/** The profile's numbers over the last `days` days: sessions, pull requests opened, reviews, landings. */
export function activityStats(activity: readonly { session: string; kind: ActivityKind; at: number }[], now: number, days = 30) {
  const since = now - days * 86400;
  const recent = activity.filter((a) => a.at >= since);
  const count = (k: ReturnType<typeof activityKind>) => recent.filter((a) => activityKind(a.kind) === k).length;
  return { sessions: new Set(recent.map((a) => a.session)).size, changes: count("changes"), reviews: count("reviews"), landings: count("landings") };
}
