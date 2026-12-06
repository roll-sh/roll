/**
 * Client for roll bots (docs/code/bots.md): named teammates under an owner that people mention,
 * delegate issues to and ask for reviews. The types under "§10.6" are the design's, field for
 * field, and match §8's routes; change both together. What the dashboard needs that §10.6 doesn't
 * give yet is under "Proposed", each saying why, for the server to take or answer.
 *
 * In the browser, calls go out as the viewer (their session or saved token), quietly: a public page
 * never asks anyone to sign in. Public pages (an owner's Bots tab, a bot's profile) read on the
 * server anonymously through `bots-server.ts`, and the browser asks again as the viewer
 * (`bots-data.ts`). Where this roll has no bots yet, the routes 404: every reader here says so with
 * `null` (or an empty list), never an error page.
 */

import { ApiError, codeCall } from "./code-call";
import { getToken } from "./code-token";
import { ROLL_API } from "./roll-api";

// ── §10.6 ──

export type CredentialMode = "owner_plan" | "pool" | "asker_plan" | "endpoint";
export type BotCredential = "inherit" | CredentialMode;
export type Teammates = "owner_plan" | "ask_owner" | "asker_plan";
export type DisplayState = "thinking" | "working" | "needs_you" | "blocked" | "done" | "failed";
export type SubjectKind = "change" | "work" | "chat" | "test";
export type Home =
  | { kind: "machine"; id: string; label: string }
  | { kind: "sandbox"; id: string | null; size: "small" | "medium" | "large"; label: string };
export type HomeInput = { kind: "machine"; id: string } | { kind: "sandbox"; size: "small" | "medium" | "large" };
export type Avatar = { kind: "generated" } | { kind: "image"; url: string };

export interface BotBudget {
  monthly_usd: number | null;
  session_usd: number | null;
  turn_minutes: number;
}
/** `repo`: "owner/name". */
export interface BotAccess {
  repo: string;
  level: "read" | "write";
}

export interface Bot {
  id: string;
  owner: string;
  handle: string;
  display_name: string;
  role: string;
  avatar: Avatar;
  visibility: "public" | "members";
  state: "active" | "paused" | "stopped";
  estop: boolean;
  can_lead: boolean;
  personal: boolean;
  owner_user: string | null;
  provider: string;
  model: string | null;
  effort: string | null;
  credential: BotCredential;
  endpoint_id: string | null;
  teammates: Teammates;
  home: Home;
  home_online: boolean;
  allow: string[];
  fix_checks: boolean;
  budget: BotBudget;
  instructions_rev: number;
  busy: number;
  display: DisplayState;
  created_by: string;
  created_at: number;
  updated_at: number;
}
export interface BotCreate {
  handle: string;
  display_name: string;
  role?: string;
  visibility?: "public" | "members";
  can_lead?: boolean;
  provider: string;
  model?: string | null;
  effort?: string | null;
  credential?: BotCredential;
  endpoint_id?: string | null;
  teammates?: Teammates;
  home: HomeInput;
  instructions: string;
  access: BotAccess[];
  budget?: Partial<BotBudget>;
}
export interface BotPatch {
  handle?: string;
  display_name?: string;
  role?: string;
  visibility?: "public" | "members";
  can_lead?: boolean;
  provider?: string;
  model?: string | null;
  effort?: string | null;
  credential?: BotCredential;
  endpoint_id?: string | null;
  teammates?: Teammates;
  home?: HomeInput;
  allow?: string[];
  fix_checks?: boolean;
  budget?: Partial<BotBudget>;
}
export interface Instructions {
  rev: number;
  text: string;
  edited_by: string;
  created_at: number;
  revisions: { rev: number; edited_by: string; created_at: number }[];
}
export interface MemoryEntry {
  id: string;
  repo: string | null;
  text: string;
  private: boolean;
  source: { kind: "turn"; turn: string; session: string } | { kind: "person"; user: string };
  edited_by: string | null;
  created_at: number;
  updated_at: number;
}
export interface BotUsage {
  month: string;
  turns: number;
  minutes: number;
  usd: number;
  tokens: { input: number; output: number; cache_read: number };
  by_credential: { mode: CredentialMode; turns: number; minutes: number; usd: number }[];
}
export interface AuditEntry {
  id: number;
  actor: string;
  action: string;
  detail: Record<string, unknown>;
  at: number;
}

export interface Subject {
  kind: SubjectKind;
  id: string;
  repo: string | null;
  number: number | null;
  title: string;
}
export interface SessionCreate {
  subject: { kind: "chat" | "test" } | { kind: "change" | "work"; id: string };
  message: string;
  model?: string | null;
  key: string;
}
export interface SessionSummary {
  id: string;
  bot: string;
  handle: string;
  owner: string;
  subject: Subject;
  open: boolean;
  ended: "done" | "stopped" | "failed" | "closed" | null;
  display: DisplayState;
  waiting_for: string | null;
  branch: string | null;
  change_id: string | null;
  turn_count: number;
  started_by: string;
  created_at: number;
  updated_at: number;
}
export interface Session extends SessionSummary {
  tracking: string | null;
  thread_id: string | null;
  turns: Turn[];
  requests: BotRequest[];
}
export type TurnState = "queued" | "dispatching" | "running" | "waiting" | "held" | "stopping" | "done" | "failed" | "stopped" | "refused";
export type DecidedBy = "owner.unattended" | "bot.teammates" | "bot.credential" | "owner.default_credential" | "pool.when_limited" | `request:${string}`;
export interface TurnCredential {
  mode: CredentialMode;
  decided_by: DecidedBy;
  label: string;
  provider: string;
  endpoint_id: string | null;
  plan_of: string | null;
}
export interface Loaded {
  instructions_rev: number;
  memory: string[];
  repo_files: { path: string; blob: string }[];
  skipped: { what: string; why: "private" | "size" | "other_repo" }[];
}
export interface Turn {
  id: string;
  session: string;
  seq: number;
  origin: "mention" | "delegate" | "review" | "check" | "chat" | "palette" | "schedule" | "webhook" | "slack" | "discord" | "lead" | "sweep";
  asked_by: string | null;
  principal: string;
  attended: boolean;
  message: string;
  model: string | null;
  state: TurnState;
  reason: string | null;
  reason_text: string | null;
  resume_at: number | null;
  credential: TurnCredential | null;
  home: Home | null;
  thread_id: string | null;
  run_id: string | null;
  loaded: Loaded;
  usage: { tokens: number; minutes: number; usd: number | null };
  created_at: number;
  started_at: number | null;
  ended_at: number | null;
}
export interface Report {
  status: "done" | "failed" | "needs_input";
  summary: string;
  changed: { branch: string; commits: number; pushed: boolean } | null;
  left: string[];
}
export type RequestKind = "question" | "plan" | "approve_run" | "access" | "credential" | "review_ready" | "budget" | "blocked";
export interface BotRequest {
  id: string;
  session: string;
  turn: string | null;
  kind: RequestKind;
  for_user: string | null;
  title: string;
  body: string;
  options: { id: string; label: string; primary: boolean }[];
  state: "open" | "answered" | "expired" | "withdrawn";
  answer: { option: string; text: string | null } | null;
  answered_by: string | null;
  deadline: number | null;
  on_deadline: string | null;
  created_at: number;
  answered_at: number | null;
}
export interface RequestAnswer {
  option: string;
  text?: string | null;
}

export interface OwnerBotSettings {
  default_credential: "auto" | CredentialMode;
  default_endpoint: string | null;
  unattended: "auto" | "pool" | "endpoint";
  unattended_endpoint: string | null;
  asker_fallback: string | null;
  personal_bots: boolean;
  second_person: boolean;
  estop: boolean;
  estop_by: string | null;
  estop_at: number | null;
  digest_hour: number;
  tz: string;
  /** Read-only: what "auto" means now. */
  effective_default: CredentialMode;
  updated_by: string | null;
  updated_at: number | null;
}
export interface MemberSetup {
  home: Home | null;
  providers: string[];
  home_online: boolean;
  auth: { provider: string; auth: "ready" | "missing" | "unknown" }[];
}
export interface Seat {
  member: string;
  turns_asked: number;
  turns_own_plan: number;
  turns_pool: number;
  minutes: number;
  tokens: number;
  bots: string[];
  pool_accounts: { id: string; state: PoolHealth["state"] }[];
}

export interface PoolHealth {
  state: "ready" | "limited" | "capped" | "signed_out" | "off" | "unknown";
  windows: { id: string; used_percent: number; resets_at: number | null }[];
  recovery_stage: string | null;
  checked_at: number | null;
}
export interface PoolAccount {
  id: string;
  member: string | null;
  added_by: string;
  provider: string;
  label: string;
  enabled: boolean;
  priority: number;
  weight: number;
  cap_percent: number;
  health: PoolHealth;
  requests_today: number | null;
  created_at: number;
}
export interface Pool {
  state: "creating" | "ready" | "unreachable" | "removing";
  host: Home;
  proxy_version: string;
  pool_for: "bots" | "bots_and_members";
  join_policy: "own_choice" | "org_accounts";
  strategy: "round_robin" | "fill_first" | "weighted";
  when_limited: "hold" | "fallback";
  fallback_endpoint: string | null;
  max_live: number | null;
  monthly_usd: number | null;
  live: number;
  live_limit: number;
  seal_key: string;
  /** A member sees only their own. */
  accounts: PoolAccount[];
  created_by: string;
  created_at: number;
  updated_at: number;
}
export interface PoolCreate {
  host: { kind: "sandbox" } | { kind: "machine"; id: string };
}
export interface PoolPatch {
  pool_for?: Pool["pool_for"];
  join_policy?: Pool["join_policy"];
  strategy?: Pool["strategy"];
  when_limited?: Pool["when_limited"];
  fallback_endpoint?: string | null;
  max_live?: number | null;
  monthly_usd?: number | null;
}
export interface PoolAccountPatch {
  enabled?: boolean;
  label?: string;
  cap_percent?: number;
  priority?: number;
  weight?: number;
}
export interface PoolSignin {
  id: string;
  provider: string;
  url: string;
  state: "wait" | "ok" | "error";
  error: string | null;
  account: PoolAccount | null;
  expires_at: number;
}
export interface PoolSigninFinish {
  sealed: string;
}

export interface Comment {
  id: string;
  subject: { kind: "change" | "work"; id: string; repo: string };
  author: { kind: "person"; user: string; name: string } | { kind: "bot"; bot: string; handle: string; owner: string };
  body: string;
  tracking: boolean;
  acks: { bot: string; handle: string; at: number }[];
  created_at: number;
  edited_at: number | null;
}
export interface Acceptance {
  id: string;
  text: string;
  check: string | null;
}
export interface PlanChild {
  title: string;
  bot: string;
  acceptance: Acceptance[];
  after: number[];
}
export interface Plan {
  work_id: string;
  rev: number;
  text: string;
  children: PlanChild[];
  budget_usd: number | null;
  written_by: string;
  approved_by: string | null;
  approved_at: number | null;
  created_at: number;
  revisions: { rev: number; written_by: string; approved_by: string | null; created_at: number }[];
}
export interface WorkRef {
  id: string;
  number: number;
  title: string;
  state: string;
}
export interface Mentionable {
  kind: "person" | "bot";
  name: string;
  display_name: string;
  avatar: Avatar | null;
  /** Bots: why it would hold now, or null. */
  hold: string | null;
}
export interface PublicBot {
  owner: string;
  handle: string;
  display_name: string;
  role: string;
  avatar: Avatar;
  can_lead: boolean;
  personal: boolean;
  made_by: string;
  provider: string;
  model: string | null;
  display: DisplayState;
  created_at: number;
}
export interface PublicActivity {
  session: string;
  subject: Subject;
  verb: string;
  display: DisplayState;
  at: number;
}
export interface InboxItem {
  owner: string;
  bot: PublicBot;
  request: BotRequest;
  subject: Subject;
}
export interface Digest {
  date: string;
  goals: { owner: string; work: WorkRef; done: number; total: number; blocked: WorkRef[]; needs: { user: string; count: number }[]; usd: number }[];
  sessions: SessionSummary[];
}

// ── Proposed: what the dashboard needs that §10.6 doesn't give yet ──

/**
 * A step of the live turn, as the tracking comment and the session row show it: one tool call,
 * named by kind, with the argument to show (a path, a command) and what it came to. The daemon's
 * mirror holds this for members (agents' nodes); a public subject's reader gets it only through
 * the session, so `Session` carries it as `live`. Verbs come from `kind` (`bot-state.ts`), never
 * from the server, so present and past tense always agree.
 */
export type StepKind = "read" | "search" | "edit" | "command" | "test" | "push" | "comment" | "review" | "web" | "other";
export interface LiveStep {
  id: string;
  kind: StepKind;
  /** What it acted on: `src/index.ts`, `pnpm test`, `bot/rev/a1b2`. */
  arg: string;
  /** For a group of reads or edits: how many files. */
  count: number | null;
  /** What it came to, once it's done: "2 failed", "3 commits". */
  result: string | null;
  status: "running" | "done" | "failed";
  started_at: number;
  ended_at: number | null;
}
export interface LiveSession {
  /** The turn this is about (the active one, else the latest). */
  turn: string | null;
  /** The plan as the agent last wrote it (agents' `Todo`). */
  plan: { text: string; status: "pending" | "in_progress" | "completed" | "cancelled" }[];
  /** Oldest first; the server keeps the last 50. */
  steps: LiveStep[];
  /** When the mirror last saw it do something. */
  activity_at: number | null;
}
/** `GET …/sessions/{id}` as the dashboard reads it: §10.6's `Session` with the live turn. */
export type SessionView = Session & { live?: LiveSession | null };

/**
 * A row of the mention list. §10.6's `Mentionable` has no id, but setting a delegate takes the
 * bot's id (`PATCH /v1/code/work/{id}` `{delegate: "bot_…"}`), and has no role or busy count, which
 * the list shows. Proposed: bots carry `id`, `owner`, `role` and `busy`.
 */
export type MentionOption = Mentionable & { id?: string; owner?: string; role?: string; busy?: number };

/** An issue's delegation (§2.1: `work_items.assignee` and `delegate`), as the work item carries it. */
export interface Delegation {
  assignee: string | null;
  delegate: string | null;
}

// ── paths ──

const e = encodeURIComponent;
export const ownerBotsPath = (owner: string) => `/v1/code/owners/${e(owner)}/bots`;
export const publicBotPath = (owner: string, handle: string) => `${ownerBotsPath(owner)}/${e(handle)}`;
export const activityPath = (owner: string, handle: string, before?: number) => `${publicBotPath(owner, handle)}/activity${before ? `?before=${before}` : ""}`;
const subjectBase = (s: { kind: "change" | "work"; id: string }) => `/v1/code/${s.kind === "change" ? "changes" : "work"}/${e(s.id)}`;
const botBase = (owner: string, handle: string) => `/v1/code/agents/${e(owner)}/bots/${e(handle)}`;

/** A bot's profile: `/{owner}/@{handle}`. */
export const botHref = (owner: string, handle: string) => `/${e(owner)}/@${e(handle)}`;
/** Where a session's subject is on the site: a pull request's or an issue's page; null for chats and tests. */
export function subjectHref(s: Pick<Subject, "kind" | "repo" | "number">): string | null {
  if (!s.repo || s.number === null || (s.kind !== "change" && s.kind !== "work")) return null;
  return `/${s.repo}/${s.kind === "change" ? "changes" : "work"}/${s.number}`;
}
/** How a bot is written: `@rev` among its owner's repos, `@owner/rev` elsewhere. */
export const mentionOf = (bot: { owner: string; handle: string }, repo?: string | null) =>
  repo && repo.split("/")[0]?.toLowerCase() === bot.owner.toLowerCase() ? `@${bot.handle}` : `@${bot.owner}/${bot.handle}`;

/** A route this roll doesn't serve yet (or a bot, subject or request the caller can't see). */
export const missing = (err: unknown) => err instanceof ApiError && (err.status === 404 || err.status === 405 || err.status === 501);
/**
 * A read this caller gets no answer to: a route this roll doesn't serve (rolld's gate answers a
 * route it doesn't know with 401 to nobody and 403 to a person, not 404), or one they can't read.
 * Lists read as none then: a conversation that can't be read shows nothing rather than an error.
 */
export const unreadable = (err: unknown) => missing(err) || (err instanceof ApiError && (err.status === 401 || err.status === 403));

export type BotsApi = ReturnType<typeof createBotsApi>;

export function createBotsApi(base: string, token?: string | (() => string | undefined)) {
  const { send } = codeCall(base, token);
  const get = <T>(path: string) => send<T>("GET", path, undefined, true);
  /** A list that isn't there yet reads as nothing. */
  const list = async <T>(path: string): Promise<T[] | null> => {
    try {
      return await get<T[]>(path);
    } catch (err) {
      if (unreadable(err)) return null;
      throw err;
    }
  };
  return {
    /** An owner's bots the caller may see; null where this roll has no bots. */
    ownerBots: (owner: string) => list<PublicBot>(ownerBotsPath(owner)),
    bot: (owner: string, handle: string) => get<PublicBot>(publicBotPath(owner, handle)),
    activity: (owner: string, handle: string, before?: number) => get<PublicActivity[]>(activityPath(owner, handle, before)),

    /** A pull request's conversation or an issue's comments; null where this roll has none. */
    comments: (s: { kind: "change" | "work"; id: string }) => list<Comment>(`${subjectBase(s)}/comments`),
    comment: (s: { kind: "change" | "work"; id: string }, body: string, key: string) => send<Comment>("POST", `${subjectBase(s)}/comments`, { body, key }),
    sessions: (s: { kind: "change" | "work"; id: string }) => list<SessionSummary>(`${subjectBase(s)}/bot-sessions`),
    session: (owner: string, handle: string, id: string) => get<SessionView>(`${botBase(owner, handle)}/sessions/${e(id)}`),
    message: (owner: string, handle: string, id: string, body: { message: string; model?: string | null; key: string }) =>
      send<Turn>("POST", `${botBase(owner, handle)}/sessions/${e(id)}/messages`, body),
    stop: (owner: string, handle: string, id: string) => send<Session>("POST", `${botBase(owner, handle)}/sessions/${e(id)}/stop`, {}),
    answer: (owner: string, request: string, body: RequestAnswer) => send<BotRequest>("POST", `/v1/code/agents/${e(owner)}/bots/requests/${e(request)}/answer`, body),

    /** People and the bots the caller may summon in a repo (20); null where this roll has no list. */
    mentionable: (repo: string, q: string) => list<MentionOption>(`/v1/code/repos/${repo.split("/").map(e).join("/")}/mentionable?q=${e(q)}`),
    /** Set or clear an issue's delegate (a bot's id); the person stays its assignee. */
    delegate: (work: string, bot: string | null) => send<unknown>("PATCH", `/v1/code/work/${e(work)}`, { delegate: bot }),
  };
}

/** roll bots from the browser, as the viewer. */
export const viewerBots = createBotsApi(ROLL_API, getToken);

/** An idempotency key for a POST that starts work (§8.5). */
export const newKey = () => (typeof crypto !== "undefined" && "randomUUID" in crypto ? crypto.randomUUID() : `k${Date.now().toString(36)}${Math.random().toString(36).slice(2)}`);
