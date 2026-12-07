/**
 * Client for roll bots (docs/code/bots.md): named teammates under an owner that people mention,
 * delegate issues to and ask for reviews. The types and routes are the server's as built
 * (docs/code/http-api.md, "Bots"; bots.md §8.6), slices 1 to 10, field for field; change both
 * together. What the dashboard needs that the server doesn't give yet is marked "Proposed" or "Not
 * built", each saying why, and every reader of it lives without it (a 404 reads as none).
 *
 * In the browser, calls go out as the viewer (their session or saved token), quietly: a public page
 * never asks anyone to sign in. Public pages (an owner's Bots tab, a bot's profile) read on the
 * server anonymously through `bots-server.ts`, and the browser asks again as the viewer
 * (`bots-data.ts`). Where this roll has no bots yet, the routes 404: every reader here says so with
 * `null` (or an empty list), never an error page.
 */

import { ApiError, codeCall } from "./code-call";
import { getToken, withSession } from "./code-token";
import type { SealedSecret } from "./agents-api";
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
/**
 * A generated face, seeded by `seed` (New bot's Shuffle: up to 64 of a-z, A-Z, 0-9, - and _), or by
 * the bot's owner and handle when it's null (§10.1). `image` is proposed with the avatar upload
 * (`PUT …/avatar`), which the server hasn't built: nothing offers an upload until it has.
 */
export type Avatar = { kind: "generated"; seed?: string | null } | { kind: "image"; url: string };

export interface BotBudget {
  /** On a key, null is $50 a month (`KEY_MONTHLY_USD`); plans cost nothing per turn. */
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
  /** This month's turns' `usage.usd` (keys only). */
  usd_month: number;
  last_activity: number | null;
  /** Always null until schedules (slice 11); `BotSchedule` is proposed. */
  schedule: BotSchedule | null;
}
export interface BotCreate {
  handle: string;
  display_name: string;
  /** A generated face's seed (Shuffle); null or absent, a face with no seed. */
  avatar?: Avatar | null;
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
  avatar?: Avatar | null;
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
  /** What the running turn is doing now; null when no turn runs. */
  live: SessionLive | null;
  /** The latest turn's work log, kept after it ends (members only; null for anyone else). */
  log: WorkLog | null;
}
export type TurnState = "queued" | "dispatching" | "running" | "waiting" | "held" | "stopping" | "done" | "failed" | "stopped" | "refused";
export type DecidedBy = "owner.unattended" | "bot.teammates" | "bot.credential" | "owner.default_credential" | "pool.when_limited" | `request:${string}`;
/** Recorded on the turn whatever it decided, held and refused turns too. */
export interface TurnCredential {
  /** null: nothing is set for work no one waits for (the turn holds `no_unattended`). */
  mode: CredentialMode | null;
  decided_by: DecidedBy;
  /** Words for it: "@ana's plan", "the key 'acme-anthropic'", "the org's pool". */
  label: string;
  provider: string;
  endpoint_id: string | null;
  /** Whose plan, by name. */
  plan_of: string | null;
  /** Which pool account served it: roll doesn't know (always null). */
  pool_account: string | null;
}
export interface Loaded {
  instructions_rev: number;
  memory: string[];
  repo_files: { path: string; blob: string }[];
  skipped: { what: string; why: "private" | "size" }[];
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
  /**
   * Why it holds, was refused, failed or stopped: `paused`, `plan_busy`, `plan_paced`, `budget`,
   * `no_unattended`, `asking`, `home_offline`, `no_pool`; `estop`, `bot_stopped`, `cap`,
   * `declined`, `asker_no_plan`, `personal_bots_off`, `no_access`, `no_home`; `turn_minutes`,
   * `stopped`; `no_report`, `home_refused`, `clone_failed`; `needs_input` on a done turn
   * (`turnWhy` in bot-state.ts says each).
   */
  reason: string | null;
  /** The words its end or hold showed (a chat has no tracking comment). */
  reason_text: string | null;
  /** A held turn's: when it looks again (`plan_paced`: the window's reset). Unix seconds. */
  resume_at: number | null;
  credential: TurnCredential | null;
  home: Home | null;
  thread_id: string | null;
  run_id: string | null;
  loaded: Loaded;
  /** Kept as the run goes. `usd` on a key only; `input`, `output` and `cache_read` once it has run. */
  usage: { tokens: number; minutes: number; usd: number | null; input?: number; output?: number; cache_read?: number };
  report: Report | null;
  /** Its report's summary; while it runs, what it has written so far (64 KiB at most). */
  reply: string | null;
  /** Messages sent while it ran, delivered on its next step. */
  steers: { text: string; by: string | null; at: number }[];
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
/**
 * The server opens `question`, `credential` and `blocked`; `plan` comes with leads (slice 10), and
 * `approve_run`, `access` and `review_ready` are the design's (§2.1). A turn over its budget opens
 * none: it holds (`reason: "budget"`).
 */
export type RequestKind = "question" | "plan" | "approve_run" | "access" | "credential" | "review_ready" | "blocked";
export interface BotRequest {
  id: string;
  session: string;
  turn: string | null;
  kind: RequestKind;
  for_user: string | null;
  title: string;
  body: string;
  /** None: the answer is words. */
  options: { id: string; label: string; primary: boolean }[];
  state: "open" | "answered" | "expired" | "withdrawn";
  /** `option` is null for an answer in words. */
  answer: { option: string | null; text: string | null } | null;
  answered_by: string | null;
  deadline: number | null;
  /** What happens at the deadline: one of its options' ids (`decline`), `default:<id>`, or null. */
  on_deadline: string | null;
  created_at: number;
  answered_at: number | null;
}
/** One of its options, or words when it has none (400 `bad_option` otherwise). */
export interface RequestAnswer {
  option?: string;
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
  pool_accounts: { id: string; state: PoolAccountState }[];
}

export type PoolAccountState = "ready" | "limited" | "capped" | "signed_out" | "off" | "unknown";
export interface PoolHealth {
  /** `capped`: past its member's cap; `unknown`: no quota signals yet. */
  state: PoolAccountState;
  windows: { id: string; used_percent: number; resets_at: number | null }[];
  recovery_stage: string | null;
  checked_at: number | null;
}
/** The providers a member can add an account of (`pool_limits::PROVIDERS`). */
export type PoolProvider = "claude" | "codex" | "antigravity";
export interface PoolAccount {
  id: string;
  /** null: the org's own. */
  member: string | null;
  added_by: string;
  provider: PoolProvider;
  label: string;
  enabled: boolean;
  /** -1000 to 1000: bots try the highest first (ties by age). */
  priority: number;
  /** 1 to 1000. */
  weight: number;
  /** 1 to 100: the share of each window the member lends (50 when added). */
  cap_percent: number;
  health: PoolHealth;
  /** The proxy's count isn't read: always null. */
  requests_today: null;
  created_at: number;
}
/**
 * An org's pool: a proxy on one of its machines whose `config.toml` has `[pool]` (a sandbox can't
 * host one yet: 400 `pool_sandbox`).
 */
export interface Pool {
  state: "creating" | "ready" | "unreachable" | "removing";
  host: { kind: "machine"; id: string; label: string };
  proxy_version: string;
  /** Only the org's bots: members' own agents on the pool aren't built (400 `pool_for`). */
  pool_for: "bots";
  join_policy: "own_choice" | "org_accounts";
  strategy: "round_robin" | "fill_first" | "weighted";
  when_limited: "hold" | "fallback";
  fallback_endpoint: string | null;
  max_live: number | null;
  monthly_usd: number | null;
  live: number;
  live_limit: number;
  /** The host's: seal a sign-in's address to it. Empty until the host has said it. */
  seal_key: string;
  /** Why the host couldn't be reached or set up; null when it was. */
  error: string | null;
  /** An admin sees all; a member only their own. */
  accounts: PoolAccount[];
  created_by: string;
  created_at: number;
  updated_at: number;
}
export interface PoolCreate {
  host: { kind: "machine"; id: string };
}
export interface PoolPatch {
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
  provider: PoolProvider;
  url: string;
  state: "wait" | "ok" | "error";
  error: string | null;
  account: PoolAccount | null;
  expires_at: number;
}
/**
 * The pasted address, sealed in the browser to `Pool.seal_key` (`roll-seal-v1`, associated data
 * `roll-pool-signin:<signin id>`): the box endpoint keys are sent in. 400 `bad_box` when the host
 * can't open it or the address isn't this sign-in's.
 */
export interface PoolSigninFinish {
  sealed: SealedSecret;
}

export interface Comment {
  id: string;
  subject: { kind: "change" | "work"; id: string; repo: string };
  author: { kind: "person"; user: string; name: string } | { kind: "bot"; bot: string; handle: string; owner: string };
  body: string;
  tracking: boolean;
  /** What each acknowledgement started: tie it to its session and turn by id. */
  acks: { bot: string; handle: string; session: string; turn: string; at: number }[];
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
  /** A bot's id (`bot_…`); null: no bot chosen yet. */
  bot: string | null;
  acceptance: Acceptance[];
  /** 1-based positions of earlier children it follows. */
  after: number[];
}
/**
 * A goal's plan, its newest revision. Writing one is on top of `base_rev` (409 `stale_rev`
 * otherwise), and approving names the newest `rev` (409 `stale_rev` for an older one). At most 30
 * children (429 `cap`).
 */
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
  /** Opened by someone who can't push to the repo (anyone could have): its title is theirs. */
  outside: boolean;
}
export interface Mentionable {
  kind: "person" | "bot";
  /** A person's owner name; a bot's id. */
  id: string;
  /** What follows the @: a person's name, a bot's handle (`owner/handle` from another owner). */
  name: string;
  /** Bots: whose bot. */
  owner: string | null;
  display_name: string;
  role: string | null;
  avatar: Avatar | null;
  /** Bots: as `Bot.busy`. */
  busy: number | null;
  /** Bots: why it would hold now, or null. */
  hold: string | null;
}
/** Who answers for an issue, or does it: `WorkItem.assignee` and `delegate` (slice 5). */
export interface WorkPerson {
  kind: "person" | "bot";
  id: string;
  name: string;
  display_name: string;
}
export interface PublicBot {
  id: string;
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
  /** Words a visitor may see: never a machine's name. */
  home: { kind: "machine" | "sandbox"; label: string };
  display: DisplayState;
  /** Only in repos the caller reads. `changes`: sessions that opened a change. */
  stats: { sessions: number; done: number; changes: number; last_at: number | null };
  created_at: number;
}
/** Later slices add more. */
export type ActivityKind = "landed" | "change" | "review" | "comment";
export interface PublicActivity {
  session: string;
  subject: Subject;
  kind: ActivityKind;
  /** Words for it: "is working on", "finished". */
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
/** Not built (§5.7, 9): nothing reads it until the server answers it. */
export interface Digest {
  date: string;
  goals: { owner: string; work: WorkRef; done: number; total: number; blocked: WorkRef[]; needs: { user: string; count: number }[]; usd: number }[];
  sessions: SessionSummary[];
}

// ── Proposed: what the dashboard needs that §10.6 doesn't give yet ──

/**
 * A step of the live turn, as the tracking comment and the session row show it: one tool call,
 * named by kind, with the argument to show (a path, a command) and what it came to. It comes from
 * the home's mirror, so it's gone when the mirror forgets the run. Verbs come from `kind`
 * (`bot-state.ts`), never from the server, so present and past tense always agree.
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
  /** A command's output, its last 16 KiB, for the work log's expand. Members only (null for anyone else). */
  output: string | null;
  /** Lines changed, for an edit with diffs: shown as `+12 −3`. */
  lines: { added: number; removed: number } | null;
}
export interface PlanItem {
  text: string;
  status: "pending" | "in_progress" | "completed" | "cancelled";
}
/** `Session.live`: the running turn's step and plan. */
export interface SessionLive {
  /** The step it's running; null while it thinks or writes. */
  step: LiveStep | null;
  /** The plan as the agent last wrote it (agents' `Todo`). */
  plan: PlanItem[];
}
/**
 * `Session.log`: the latest turn's work log, the steps the work log and a finished tracking comment
 * fold, which `live` (null once the turn ends) doesn't keep. Members only.
 */
export interface WorkLog {
  turn: string;
  plan: PlanItem[];
  /** Oldest first; the server keeps the last 50. */
  steps: LiveStep[];
  /** When the mirror last saw it do something. */
  activity_at: number | null;
}
/** `GET …/sessions/{id}` as the dashboard reads it. */
export type SessionView = Session;

/**
 * The mention list's row is §10.6's `Mentionable`. Proposed: `GET /v1/code/repos/{owner}/{repo}/
 * mentionable` isn't built; without it the list offers the bots the viewer can read (`ownerBots`).
 */
export type MentionOption = Mentionable;

/** One revision of a bot's instructions with its text (`GET …/instructions/{rev}`). */
export interface InstructionsRevision {
  rev: number;
  text: string;
  edited_by: string;
  created_at: number;
}

/**
 * Proposed (slice 11): when a bot takes work (on/off by hours, pause until). `Bot.schedule` is null
 * until then. Work that arrives outside the hours would be held (`off_hours`) until they start.
 */
export interface BotSchedule {
  mode: "always" | "hours";
  /** 0 = Sunday … 6 = Saturday. */
  days: number[];
  /** "09:00", in `tz`. */
  from: string;
  to: string;
  tz: string;
  /** Unix seconds: paused until then, then back on its own. */
  pause_until: number | null;
}

/**
 * What the New bot form and the credential picker may choose from, for one owner, in one read
 * (`GET …/bots/options`): the owner's machines and, when this server runs them, a sandbox (whose
 * providers aren't known until it's made: its list is empty), each with its providers' sign-in
 * state and models; the endpoints by name (never a key); and the repos the caller can grant.
 */
export interface BotOptions {
  homes: HomeOption[];
  endpoints: { id: string; name: string; kind: string; keys_only: boolean }[];
  repos: { repo: string; level: "read" | "write" }[];
  /** Whether the caller may make bots here (`Code::manages`). */
  manage: boolean;
}
export interface HomeOption {
  home: HomeInput;
  label: string;
  online: boolean;
  providers: { id: string; name: string; auth: "ready" | "missing" | "unknown"; models: { id: string; name: string; default: boolean; efforts: string[] }[] }[];
}

/**
 * A lead's goal as the team view reads it (§5.7, `GET /v1/code/work/{id}/goal`): the plan and its
 * revisions, each child with its bot, state, blockers, spend and pull request, and roll's lines
 * about it. A lead makes at most 30 issues a goal and 10 an hour, and hands one issue out at most
 * 3 times (the 4th opens a `blocked` request for the goal's approver). The goal's status comment
 * and `WorkItem.parent_id`/`acceptance` in answers aren't built.
 */
export interface Goal {
  work: WorkRef & { repo: string };
  lead: PublicBot;
  state: "planning" | "approved" | "running" | "done" | "stopped";
  plan: Plan | null;
  /** The open plan request, while the plan waits for approval. */
  request: BotRequest | null;
  /** The last "Ask for changes" on the newest revision, until the lead writes the next one. */
  changes_asked: { by: string; text: string | null; at: number } | null;
  children: GoalChild[];
  /** Spent on the goal and its issues. */
  usd: number;
  /** The approved plan's, set aside when it was approved. */
  budget_usd: number | null;
  /** roll's words, not the lead's: "3 of 6 done · 1 blocked · …"; null with no children. */
  digest: string | null;
  updated_at: number;
}
export interface GoalChild {
  work: WorkRef;
  bot: PublicBot | null;
  display: DisplayState | null;
  /** The child's open session, for its row's door. */
  session: string | null;
  /** The issues it's still waiting for (open blockers: not `done` or `closed`). */
  blocked_by: number[];
  /** Every issue it was set to follow, done or not. */
  after: number[];
  change: { number: number; title: string; state: string; checks: "passing" | "failing" | "pending" | null } | null;
  usd: number;
  started_at: number | null;
  ended_at: number | null;
  /** Quiet for 30m (§7.5): when the sweep last saw it move. */
  quiet_since: number | null;
  /**
   * roll's line about it, in a sentence: "Waiting for #12.", "Change #14 landed; not done until a
   * review by roll or a bot other than @docs." (what's missing, when it isn't done).
   */
  digest: string;
  /**
   * Done only when its change landed through the merge queue, green at the landed head and
   * reviewed by roll or a bot other than its worker (§5.7, 7). A session that ended `done` isn't.
   */
  done: boolean;
}

/**
 * Something a bot is asked on a schedule (§11, "a schedule" among the ways in; turns with origin
 * `schedule`): what it's asked, when (a cron line in a time zone, as automations' schedule trigger
 * takes it), on or off, and when it runs next. Each run is a chat session of its own, unattended
 * (§6.4: unattended work runs on the owner's `unattended` setting). §8 has no route for these;
 * proposed: `GET|POST …/bots/{handle}/schedules`, `PATCH|DELETE …/schedules/{id}`, and
 * `POST …/schedules/{id}/run` (Run now, with an idempotency key) answering the session it started.
 * The server works out `next_run_at`; the dashboard never evaluates cron itself.
 */
export interface ScheduledAsk {
  id: string;
  bot: string;
  message: string;
  cron: string;
  timezone: string;
  enabled: boolean;
  /** Unix seconds; null while it's off. */
  next_run_at: number | null;
  /** The last run: when, its session and how it went. */
  last: { at: number; session: string; display: DisplayState } | null;
  created_by: string;
  created_at: number;
  updated_at: number;
}
export interface ScheduledAskInput {
  message: string;
  cron: string;
  timezone: string;
  enabled: boolean;
}

/** A bot as `/app/bots` and its page read it. */
export type BotRow = Bot;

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
/** What a subject is called: its title, or "Chat"/"Test chat" for a chat (roll gives a chat no title). */
export function subjectTitle(s: Pick<Subject, "kind" | "title">): string {
  if (s.title.trim()) return s.title;
  return s.kind === "test" ? "Test chat" : s.kind === "chat" ? "Chat" : "Untitled";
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
    /** Every bot session on a subject, whole (turns, requests, the tracking comment's id). */
    sessions: (s: { kind: "change" | "work"; id: string }) => list<Session>(`${subjectBase(s)}/bot-sessions`),
    session: (owner: string, handle: string, id: string) => get<SessionView>(`${botBase(owner, handle)}/sessions/${e(id)}`),
    message: (owner: string, handle: string, id: string, body: { message: string; model?: string | null; key: string }) =>
      send<Turn>("POST", `${botBase(owner, handle)}/sessions/${e(id)}/messages`, body),
    stop: (owner: string, handle: string, id: string) => send<Session>("POST", `${botBase(owner, handle)}/sessions/${e(id)}/stop`, {}),
    answer: (owner: string, request: string, body: RequestAnswer) => send<BotRequest>("POST", `/v1/code/agents/${e(owner)}/bots/requests/${e(request)}/answer`, body),

    /**
     * Who the mention list offers in a repo. The route is proposed; where this roll doesn't answer it
     * (404, 401 or 403, as rolld does), the repo owner's bots the caller may see (`ownerBots`), filtered
     * by the word typed.
     */
    mentionable: async (repo: string, q: string): Promise<MentionOption[] | null> => {
      const got = await list<MentionOption>(`/v1/code/repos/${repo.split("/").map(e).join("/")}/mentionable?q=${e(q)}`);
      if (got) return got;
      const owner = repo.split("/")[0];
      const bots = await list<PublicBot>(ownerBotsPath(owner));
      if (!bots) return null;
      const word = q.toLowerCase();
      return bots
        .filter((b) => !word || b.handle.toLowerCase().includes(word) || b.display_name.toLowerCase().includes(word))
        .map((b) => ({ kind: "bot", id: b.id, name: b.handle, owner: b.owner, display_name: b.display_name, role: b.role, avatar: b.avatar, busy: null, hold: null }));
    },
    /** Set or clear an issue's delegate (a bot's id); the person stays its assignee. */
    delegate: (work: string, bot: string | null) => send<unknown>("PATCH", `/v1/code/work/${e(work)}`, { delegate: bot }),

    // ── the app (§8.1, §8.2, §8.4) ──

    /** An owner's bots as a member reads them; null where this roll has no bots or the caller isn't a member. */
    bots: (owner: string) => list<BotRow>(`/v1/code/agents/${e(owner)}/bots`),
    appBot: (owner: string, handle: string) => get<BotRow>(botBase(owner, handle)),
    /** Whether a handle is free: a 404 is free. */
    handleFree: async (owner: string, handle: string): Promise<boolean> => {
      try {
        await get<unknown>(botBase(owner, handle));
        return false;
      } catch (err) {
        if (err instanceof ApiError && err.status === 404) return true;
        throw err;
      }
    },
    options: (owner: string) => get<BotOptions>(`/v1/code/agents/${e(owner)}/bots/options`),
    create: (owner: string, body: BotCreate) => send<Bot>("POST", `/v1/code/agents/${e(owner)}/bots`, body),
    patch: (owner: string, handle: string, body: BotPatch) => send<BotRow>("PATCH", botBase(owner, handle), body),
    remove: (owner: string, handle: string) => send<null>("DELETE", botBase(owner, handle)),
    /** Proposed (not built): a square PNG or WebP, at most 512 KiB. Nothing calls it until the server has it. */
    avatar: (owner: string, handle: string, image: Blob) => sendBlob<Bot>("PUT", `${botBase(owner, handle)}/avatar`, image),
    /** Admins: new turns hold (`paused`); a running one finishes. */
    pause: (owner: string, handle: string) => send<Bot>("POST", `${botBase(owner, handle)}/pause`, {}),
    /** Admins: held turns look again at once. */
    resume: (owner: string, handle: string) => send<Bot>("POST", `${botBase(owner, handle)}/resume`, {}),
    /** On: any member; off: an admin (403 a member). On stops each of its open sessions. */
    estop: (owner: string, handle: string, on: boolean) => send<Bot>("POST", `${botBase(owner, handle)}/estop`, { on }),
    /** As `estop`, for every bot of the owner and any bot in its repos. */
    estopAll: (owner: string, on: boolean) => send<OwnerBotSettings>("POST", `/v1/code/agents/${e(owner)}/bots/estop`, { on }),

    instructions: (owner: string, handle: string) => get<Instructions>(`${botBase(owner, handle)}/instructions`),
    revision: (owner: string, handle: string, rev: number) => get<InstructionsRevision>(`${botBase(owner, handle)}/instructions/${rev}`),
    setInstructions: (owner: string, handle: string, text: string, base_rev: number) => send<Instructions>("PUT", `${botBase(owner, handle)}/instructions`, { text, base_rev }),
    memory: (owner: string, handle: string, repo?: string) => get<MemoryEntry[]>(`${botBase(owner, handle)}/memory${repo ? `?repo=${e(repo)}` : ""}`),
    remember: (owner: string, handle: string, text: string, repo: string | null) => send<MemoryEntry>("POST", `${botBase(owner, handle)}/memory`, { text, repo }),
    editMemory: (owner: string, handle: string, id: string, text: string) => send<MemoryEntry>("PATCH", `${botBase(owner, handle)}/memory/${e(id)}`, { text }),
    forget: (owner: string, handle: string, id: string) => send<null>("DELETE", `${botBase(owner, handle)}/memory/${e(id)}`),
    access: (owner: string, handle: string) => get<BotAccess[]>(`${botBase(owner, handle)}/access`),
    setAccess: (owner: string, handle: string, access: BotAccess[]) => send<BotAccess[]>("PUT", `${botBase(owner, handle)}/access`, access),
    usage: (owner: string, handle: string, month?: string) => get<BotUsage>(`${botBase(owner, handle)}/usage${month ? `?month=${e(month)}` : ""}`),
    audit: (owner: string, handle: string, before?: number) => get<AuditEntry[]>(`${botBase(owner, handle)}/audit${before ? `?before=${before}` : ""}`),
    botSessions: (owner: string, handle: string, open = false) => list<SessionSummary>(`${botBase(owner, handle)}/sessions${open ? "?open=1" : ""}`),
    /** A chat, a test chat (New bot's, once the bot is made) or a session on a change or an issue. */
    startSession: (owner: string, handle: string, body: SessionCreate) => send<SessionView>("POST", `${botBase(owner, handle)}/sessions`, body),
    /** Proposed (slice 11): a bot's scheduled asks; null where this roll has none (none has yet). */
    schedules: (owner: string, handle: string) => list<ScheduledAsk>(`${botBase(owner, handle)}/schedules`),
    addSchedule: (owner: string, handle: string, body: ScheduledAskInput) => send<ScheduledAsk>("POST", `${botBase(owner, handle)}/schedules`, body),
    editSchedule: (owner: string, handle: string, id: string, body: Partial<ScheduledAskInput>) => send<ScheduledAsk>("PATCH", `${botBase(owner, handle)}/schedules/${e(id)}`, body),
    removeSchedule: (owner: string, handle: string, id: string) => send<null>("DELETE", `${botBase(owner, handle)}/schedules/${e(id)}`),
    runSchedule: (owner: string, handle: string, id: string) => send<SessionView>("POST", `${botBase(owner, handle)}/schedules/${e(id)}/run`, { key: newKey() }),

    settings: (owner: string) => get<OwnerBotSettings>(`/v1/code/agents/${e(owner)}/bots/settings`),
    saveSettings: (owner: string, s: Partial<OwnerBotSettings>) => send<OwnerBotSettings>("PUT", `/v1/code/agents/${e(owner)}/bots/settings`, s),
    me: (owner: string) => get<MemberSetup>(`/v1/code/agents/${e(owner)}/bots/me`),
    setMe: (owner: string, body: { home: HomeInput | null; providers: string[] }) => send<MemberSetup>("PUT", `/v1/code/agents/${e(owner)}/bots/me`, body),
    seats: (owner: string, month?: string) => get<Seat[]>(`/v1/code/agents/${e(owner)}/bots/seats${month ? `?month=${e(month)}` : ""}`),
    ownerAudit: (owner: string, before?: number) => get<AuditEntry[]>(`/v1/code/agents/${e(owner)}/bots/audit${before ? `?before=${before}` : ""}`),

    /** The org's pool; null when it has none (404 `no_pool`). */
    pool: async (org: string): Promise<Pool | null> => {
      try {
        return await get<Pool>(`/v1/code/agents/${e(org)}/bots/pool`);
      } catch (err) {
        if (missing(err)) return null;
        throw err;
      }
    },
    createPool: (org: string, body: PoolCreate) => send<Pool>("POST", `/v1/code/agents/${e(org)}/bots/pool`, body),
    patchPool: (org: string, body: PoolPatch) => send<Pool>("PATCH", `/v1/code/agents/${e(org)}/bots/pool`, body),
    removePool: (org: string) => send<null>("DELETE", `/v1/code/agents/${e(org)}/bots/pool`),
    startSignin: (org: string, provider: string) => send<PoolSignin>("POST", `/v1/code/agents/${e(org)}/bots/pool/signins`, { provider }),
    signin: (org: string, id: string) => get<PoolSignin>(`/v1/code/agents/${e(org)}/bots/pool/signins/${e(id)}`),
    finishSignin: (org: string, id: string, body: PoolSigninFinish) => send<PoolSignin>("POST", `/v1/code/agents/${e(org)}/bots/pool/signins/${e(id)}/finish`, body),
    cancelSignin: (org: string, id: string) => send<null>("DELETE", `/v1/code/agents/${e(org)}/bots/pool/signins/${e(id)}`),
    patchAccount: (org: string, id: string, body: PoolAccountPatch) => send<PoolAccount>("PATCH", `/v1/code/agents/${e(org)}/bots/pool/accounts/${e(id)}`, body),
    removeAccount: (org: string, id: string) => send<null>("DELETE", `/v1/code/agents/${e(org)}/bots/pool/accounts/${e(id)}`),

    /** The viewer's Needs you across every owner, newest first (at most 200); null where this roll has no bots. */
    inbox: () => list<InboxItem>("/v1/code/bots/inbox"),
    /** Not built (§5.7, 9): the morning digest. Nothing calls it until the server has it. */
    digest: (date?: string) => get<Digest>(`/v1/code/bots/digest${date ? `?date=${e(date)}` : ""}`),
    goal: (work: string) => get<Goal>(`/v1/code/work/${e(work)}/goal`),
    plan: (work: string) => get<Plan>(`/v1/code/work/${e(work)}/plan`),
    approvePlan: (work: string, rev: number) => send<Plan>("POST", `/v1/code/work/${e(work)}/plan/approve`, { rev }),
  };

  async function sendBlob<T>(method: string, path: string, body: Blob): Promise<T> {
    const t = typeof token === "function" ? token() : token;
    const res = await fetch(`${base}${path}`, withSession({ method, body, headers: { "content-type": body.type || "application/octet-stream", ...(t ? { authorization: `Bearer ${t}` } : {}) } }));
    const data = await res.json().catch(() => null);
    if (!res.ok) throw new ApiError((data as { error?: string } | null)?.error ?? `${res.status} ${res.statusText}`, res.status, data);
    return data as T;
  }
}

/** roll bots from the browser, as the viewer. */
export const viewerBots = createBotsApi(ROLL_API, getToken);

/** An idempotency key for a POST that starts work (§8.5). */
export const newKey = () => (typeof crypto !== "undefined" && "randomUUID" in crypto ? crypto.randomUUID() : `k${Date.now().toString(36)}${Math.random().toString(36).slice(2)}`);
