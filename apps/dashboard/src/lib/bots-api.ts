/**
 * Client for roll bots (docs/code/bots.md): named teammates under an owner that people mention,
 * delegate issues to and ask for reviews. The types and routes are the server's as built
 * (docs/code/http-api.md, "Bots"; bots.md §8.6), through slice 11, field for field; change both
 * together. Where this roll has no bots, every route 404s and every reader lives without it.
 *
 * In the browser, calls go out as the viewer (their session or saved token), quietly: a public page
 * never asks anyone to sign in. Public pages (an owner's Bots tab, a bot's profile) read on the
 * server anonymously through `bots-server.ts`, and the browser asks again as the viewer
 * (`bots-data.ts`). Where this roll has no bots yet, the routes 404: every reader here says so with
 * `null` (or an empty list), never an error page.
 */

import { ApiError, codeCall } from "./code-call";
import { getToken } from "./code-token";
import type { SealedSecret } from "./agents-api";
import type { Carried } from "./sent";
import { ROLL_API } from "./roll-api";

// ── §10.6 ──

export type CredentialMode = "owner_plan" | "pool" | "asker_plan" | "endpoint" | "gateway";
export type BotCredential = "inherit" | CredentialMode;
export type Teammates = "owner_plan" | "ask_owner" | "asker_plan";
/** `stopped`: its last turn was stopped. */
export type DisplayState = "thinking" | "working" | "needs_you" | "blocked" | "done" | "failed" | "stopped";
export type SubjectKind = "change" | "work" | "chat";
export type Home =
  | { kind: "machine"; id: string; label: string }
  /** `id`: the sandbox's machine once provisioned, including while asleep. `size`: one of the server's sandbox sizes. */
  | { kind: "sandbox"; id: string | null; size: string; label: string }
  /** Whichever machine has `role` at each turn (docs/code/agents.md, "Roles"); `id`: the one it is now, if any. */
  | { kind: "role"; role: string; id: string | null; label: string };
/** A sandbox with no size takes the server's first. */
export type HomeInput = { kind: "machine"; id: string } | { kind: "sandbox"; size?: string } | { kind: "role"; role: string };

/** Whether an option of `…/bots/options` is the home a bot has. */
export function sameHome(option: HomeInput, home: Home | HomeInput): boolean {
  if (home.kind === "machine") return option.kind === "machine" && option.id === home.id;
  if (home.kind === "role") return option.kind === "role" && option.role === home.role;
  return option.kind === "sandbox";
}
/** The colours a bot's head may have (§10.1): the server keeps the name, `globals.css` the tokens. No orange. */
export const BOT_COLORS = ["blue", "sky", "teal", "green", "lime", "yellow", "red", "pink", "violet", "slate"] as const;
export type BotColor = (typeof BOT_COLORS)[number];
/**
 * A generated face, seeded by `seed` (the face picked when it was made: up to 64 of a-z, A-Z, 0-9,
 * - and _), or by the bot's owner and handle when it's null, in `color` (null: the dashboard draws
 * one, §10.1). The server makes no `image` (there's no upload); a face reads one if it ever comes.
 */
export type Avatar = { kind: "generated"; seed?: string | null; color?: BotColor | null } | { kind: "image"; url: string };

export interface BotBudget {
  /** On a key, null is $50 a month (`KEY_MONTHLY_USD`); plans cost nothing per turn. */
  monthly_usd: number | null;
  session_usd: number | null;
  turn_minutes: number;
  /** A lead's cap on one goal's issues (and a plan's children): 1 to 200, 30 when unset. */
  goal_children: number;
}
/** `repo`: "owner/name". */
export interface BotAccess {
  repo: string;
  level: "read" | "write";
}

/** An explicit list, including [], always switches off automatic access to new repositories. */
export type BotAccessInput = { mode: "full" } | BotAccess[];
export interface BotAccessSettings {
  mode: "full" | "selected";
  manage: boolean;
  repos: BotAccess[];
  /** Choices for an admin editing a selection. With Full access the list above covers them. */
  available: BotAccess[];
  selection_limit: number;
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
  access_mode: BotAccessSettings["mode"];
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
  /** It may use its owner's GitHub connection to find and import repositories (§4.6; default on). */
  github_signin: boolean;
  instructions_rev: number;
  busy: number;
  display: DisplayState;
  created_by: string;
  created_at: number;
  updated_at: number;
  /** ms: when the server read this record. Of two, the later read is the newer (`updated_at` is in seconds and a step or a report doesn't move it). */
  as_of?: number;
  /** This month's turns' `usage.usd` (keys only). */
  usd_month: number;
  last_activity: number | null;
  /** Why it waits: its oldest held turn's reason, words and when it looks again; null when none is held. */
  waiting: Held | null;
  /**
   * The caller's own chat with it: null before they wrote to it (and for a caller who can't chat);
   * absent in a `bot` event that isn't the caller's own (keep the one shown).
   */
  chat?: ChatSummary | null;
  /** The lead it reports to, by handle (a manager's team: docs/code/bots.md §5.11); null for none. */
  reports_to: string | null;
  /** The bots that report to it, by handle: a lead's team. */
  team: string[];
  /** Its reach into roll's platform (docs/code/bots.md §5.14). */
  platform: BotPlatform;
}

/**
 * A bot's reach into roll's platform (docs/code/bots.md §5.14): its turns' `platform` MCP server,
 * a grant within the turn's person (making and changing allowed; deleting, administering, deploying
 * to a protected environment and revealing a credential asked of them, as a card in the chat).
 * `products` and `projects` null are the defaults: every product in `available`, every project the
 * person reaches (and new ones). A list of projects keeps it to them, and it makes no new project.
 */
export interface BotPlatform {
  enabled: boolean;
  /** Of `available`; null: all of them. */
  products: string[] | null;
  /** Workspace project ids (`prj_…`, at most 20); null: every project its person reaches. */
  projects: string[] | null;
  /** What this deployment runs that a bot may reach (`DEFAULT_PRODUCTS` as far as it runs them). */
  available: string[];
  /** What its turns reach now: empty when it's off, or the platform isn't on here. */
  reaches: string[];
}

/** `BotPatch.platform`: the fields given change; null sets one back to its default. 400 `bad_product` for one outside `available`'s list (never `access`, `agents`, `code`, `mcp` or `packages`). An admin's or the person's; a bot's turn gets 403 `not_yours_to_change`. */
export interface BotPlatformInput {
  enabled?: boolean;
  products?: string[] | null;
  projects?: string[] | null;
}
/** The caller's one chat with a bot, as its row in the sidebar says it. */
export interface ChatSummary {
  id: string;
  /** Whether this chat has an unfinished turn. A question can remain open after it ends. */
  active?: boolean;
  display: DisplayState;
  updated_at: number;
  /** ms: when the server read this record. Of two, the later read is the newer (`updated_at` is in seconds and a step or a report doesn't move it). */
  as_of?: number;
  /**
   * The newest turn's last word (its first line, plain, at most 200 characters): the bot's answer,
   * roll's words for an end without one, else what was asked (`me`; `roll` for a schedule's or a
   * carry-on's). Another bot's words (§5.10) are `asked` (its message to this bot) and `answered`
   * (its answer to what this bot asked), with `by` that bot's handle.
   */
  last: ChatLast | null;
  /** The bot's finished replies and requests since the person last read the chat. */
  unread: number;
}
export interface ChatLast {
  text: string;
  at: number;
  from: "bot" | "me" | "roll" | "asked" | "answered";
  /** The other bot whose words the line is (`asked`, `answered`); null otherwise. */
  by: string | null;
}
/** A held turn's reason, its words and when it looks again (Unix seconds): `Bot.waiting`, `SessionSummary.held`. */
export interface Held {
  reason: string;
  text: string;
  resume_at: number | null;
}
/** `SessionSummary.halted`: why a session's newest turn didn't run or didn't finish. */
export interface Halted {
  state: "refused" | "failed" | "stopped";
  reason: string | null;
  text: string;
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
  access?: BotAccessInput;
  budget?: Partial<BotBudget>;
  /** A lead of the owner it reports to. */
  reports_to?: string | null;
  /** Default on (§4.5). */
  github_signin?: boolean;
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
  /** The person's or an admin's switch, never a bot's (§4.5). */
  github_signin?: boolean;
  /** A lead of the owner; 400 when it names no lead, `cycle` when that lead reports (through its leads) to this bot, `too_deep` past 8 leads up. */
  reports_to?: string | null;
  platform?: BotPlatformInput;
}

/**
 * What a bot's turn changed of bots and routines (docs/code/bots.md §4.4), a receipt on the turn:
 * roll's one line ("Made @ivy") and, while `undoable` and not `undone_at`, an Undo for the person
 * the turn worked for or an admin (`POST …/actions/{id}/undo`; 409 `undone`, `in_use`, `not_undoable`).
 */
export type BotActionKind =
  | "bot.created" | "self.updated" | "bot.updated" | "bot.paused" | "bot.resumed" | "routine.created" | "routine.updated" | "routine.removed"
  /** A repo the turn made in its space (§4.5): not undoable here. */
  | "repo.created"
  /** A GitHub repository imported on the person's yes (§4.6): `target` is the new repo (`repo_…`); not undoable. */
  | "repo.imported"
  /** The turn's person's own profile (§7.9): only that person undoes these, never an admin. */
  | "profile.saved" | "profile.forgotten"
  /** What it made on roll's platform (§5.14). */
  | "resource.created"
  /** The turn read outside text and its threads in full access dropped to auto_edit ("Its own sandbox"): `target` is the turn; not undoable. */
  | "turn.lowered"
  /** A message bringing outside text into the running turn waits until its threads ask before a command ("Its own sandbox"): `target` is the turn; not undoable. */
  | "steer.held"
  /** The bot moved from a home sandbox roll has no record of it making to a new one of its own; the old one is left as it was ("Its own sandbox"): `target` is the turn; not undoable. */
  | "home.moved"
  /** A chat from before full access on its own sandbox went on: its commands ask first; a fresh chat runs without asking ("Its own sandbox"): `target` is the turn; not undoable. */
  | "fresh.needed";
export interface BotAction {
  id: string;
  kind: BotActionKind;
  /** A bot (`bot_…`), a routine (`bsc_…`), a repo (`repo_…`), a profile entry (`ppf_…`), or what it made on roll's platform (`<product>:<id>`, `resource.created`). */
  target: string;
  text: string;
  at: number;
  undone_at: number | null;
  /** `resource.created`: only where its product has a delete route. Its Undo is the presser's own delete, as them (the product refuses one in use: 409 `in_use`). */
  undoable: boolean;
  /** `resource.created`: its card on its project's canvas (`/dashboard/projects/{id}?resource={kind}:{id}`); null when it's in none. */
  link?: string | null;
  /** `repo.imported`: the repo's import, live over the agents stream (§4.6). */
  import?: RepoImport | null;
}
/** A repo's import as a bot's card and receipt show it, live: importing, then done or error (with why). */
export interface RepoImport {
  state: "importing" | "done" | "error";
  commits: number;
  total: number | null;
  error: string | null;
}

/**
 * A message a bot's turn sent another bot (§5.10): `ask` wants the answer, `work` hands work over
 * and wants the report, `tell` wants nothing back. The receiving turn (`turn`) is a turn in the root
 * person's own chat with `bot`; `reply` is its report's first lines, or roll's words for a stall
 * or a failure.
 */
export interface Exchange {
  id: string;
  /** The receiver's handle. */
  bot: string;
  owner: string;
  /** The sender's handle. */
  from: string;
  mode: "ask" | "work" | "tell";
  message: string;
  state: "sent" | "running" | "answered" | "stopped" | "stalled" | "failed";
  reply: string | null;
  turn: string | null;
  at: number;
  ended_at: number | null;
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
  /** A turn wrote it while it held outsiders' words: turns load it fenced until an admin confirms it. */
  untrusted: boolean;
  confirmed_by: string | null;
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
/** What each of an owner's bots did a day (UTC), 30 of them, today the last; only bots that did something. */
export interface BotsDays {
  /** Unix day of the first. */
  start: number;
  bots: { handle: string; turns: number[]; minutes: number[]; tokens: number[] }[];
}
export interface AuditEntry {
  id: number;
  /** The bot the row is about, `@handle`; null for the owner's own settings. */
  bot: string | null;
  actor: string;
  action: string;
  detail: Record<string, unknown>;
  at: number;
}

export interface Subject {
  kind: SubjectKind;
  /** A chat's is null. */
  id: string | null;
  repo: string | null;
  number: number | null;
  /** A chat's is "Chat"; "" for a change or issue that's gone. */
  title: string;
  /** A change or issue by someone who can't push to the repo (a fork's, a stranger's GitHub
   * issue): its title, and what the session's turns were asked and said, are theirs. */
  outside?: boolean;
}
export interface SessionCreate {
  subject: { kind: "change" | "work"; id: string };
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
  /** Why its turn waits: its oldest held turn's. */
  held: Held | null;
  /** With no turn under way, its newest turn's end when that was refused, failed or stopped (`text` is its `reason_text`). */
  halted: Halted | null;
  branch: string | null;
  change_id: string | null;
  turn_count: number;
  started_by: string;
  created_at: number;
  updated_at: number;
  /** ms: when the server read this record. Of two, the later read is the newer (`updated_at` is in seconds and a step or a report doesn't move it). */
  as_of?: number;
}
export interface Session extends SessionSummary {
  tracking: string | null;
  thread_id: string | null;
  turns: Turn[];
  requests: BotRequest[];
  /** What the running turn is doing now; null when no turn runs. */
  live: SessionLive | null;
  /** A work log for each of its latest 10 turns that ran, newest first, kept after they end (members only; `[]` for anyone else). */
  logs: WorkLog[];
}
/**
 * The caller's one chat with a bot (`GET …/chat`): a session that never closes, one page of its
 * turns (oldest first), the page before it (`older`, null at the start), where the person started
 * fresh, and when they last read it. An empty chat has `id: null` until the first message.
 */
export interface Chat extends Omit<Session, "id"> {
  id: string | null;
  older: number | null;
  /** Where the person started fresh, oldest first: after the turn whose `seq` is `after`. */
  fresh: { at: number; after: number }[];
  read_at: number | null;
  summary: ChatSummary | null;
  /** Where this chat's new things go, once its person answered a "where" card (§4.5); null: not
   * chosen (the turn's own rules decide, or the next make asks). Start fresh clears it. */
  space?: Space | null;
}
export type TurnState = "queued" | "dispatching" | "running" | "waiting" | "held" | "stopping" | "done" | "failed" | "stopped" | "refused";
export type DecidedBy = "owner.unattended" | "bot.teammates" | "bot.credential" | "owner.default_credential" | "pool.when_limited" | `request:${string}`;
/** Recorded on the turn whatever it decided, held and refused turns too. */
export interface TurnCredential {
  /** null: nothing is set for work no one waits for (the turn holds `no_unattended`). */
  mode: CredentialMode | null;
  decided_by: DecidedBy;
  /** Words for it: "@ana's plan", "the key 'acme-anthropic'", "the org's pool", "the model gateway". */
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
  /** How many of the turn's person's preferences it loaded (§7.9): a count, never the text. */
  preferences?: number;
  /** How many facts its person's own bot learned about their setup it loaded (§7.9). */
  facts?: number;
}
export interface Turn {
  id: string;
  session: string;
  seq: number;
  /**
   * `carry_on`: roll's own turn after a plan's limit reset (its message is roll's words to the bot,
   * not a person's). `exchange`: another bot's message (`relayed_by`); `bot`: the answers to what
   * this bot sent, coming back; `progress`: roll's line about a manager's goal, with no model turn.
   */
  origin: "mention" | "delegate" | "review" | "check" | "chat" | "palette" | "schedule" | "webhook" | "slack" | "discord" | "lead" | "sweep" | "carry_on" | "exchange" | "bot" | "progress";
  asked_by: string | null;
  principal: string;
  attended: boolean;
  message: string;
  /** The bot that sent it (a handle): an `exchange` turn's. */
  relayed_by: string | null;
  /** The person's turn the chain started from. */
  root_turn: string | null;
  /** What it sent other bots. */
  exchanges: Exchange[];
  /** What it changed of bots and routines: its receipts. */
  actions: BotAction[];
  /** The agents its run started (§5.13), as they were when it ended (one still going then is `stopped`); `[]` while it runs (`SessionLive.agents` has them) and for one that started none. At most 16. */
  agents: LiveAgent[];
  model: string | null;
  state: TurnState;
  /**
   * Why it holds, was refused, failed or stopped: `paused`, `plan_busy`, `plan_paced`, `budget`,
   * `no_unattended`, `asking`, `home_offline`, `home_starting`, `no_pool`; `estop`, `bot_stopped`, `cap`,
   * `declined`, `asker_no_plan`, `personal_bots_off`, `no_access`, `no_home`; `turn_minutes`,
   * `stopped`; `no_report`, `home_refused`, `clone_failed`, `agent_no_checkout`; `needs_input` on a done turn
   * (`turnWhy` in bot-state.ts says each).
   */
  reason: string | null;
  /**
   * The words its end or hold showed (a chat has no tracking comment). Null for a plain done (its
   * time is `ended_at − started_at`); "It needs an answer to go on." for `needs_input`.
   */
  reason_text: string | null;
  /** A held turn's: when it looks again (`plan_paced`, `plan_limit`, `pool_limited`: the reset). Unix seconds. */
  resume_at: number | null;
  credential: TurnCredential | null;
  home: Home | null;
  thread_id: string | null;
  run_id: string | null;
  loaded: Loaded;
  /** Kept as the run goes. `usd` on a key only; `input`, `output` and `cache_read` are 0 until known. */
  usage: { tokens: number; minutes: number; usd: number | null; input: number; output: number; cache_read: number };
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
 * none: it holds (`reason: "budget"`). The provider's own request on the bot's thread is an
 * `approval` (options `accept`, `accept_for_session`, `decline`, `cancel`) or a `question` (one:
 * choices `o0`, `o1`… or words; several: words that answer each), with `thread_request` set.
 */
/** `BotRequest.platform`. */
export interface PlatformAsk {
  approval: string;
  tool: string | null;
  product: string;
  action: string;
  resource: string | null;
  /** The turn holds outside text (the flow guard asked, or it read an outsider's words): the card says so, since its words may be a stranger's. */
  outside: boolean;
  /** The call makes something (its route is a create). */
  creates?: boolean;
  /** What it makes: the request's name, at most 64 characters; never a field that holds a value. */
  name?: string | null;
  /** The project it goes in, by name. */
  project?: string | null;
  environment?: string | null;
  /** The card shows less than the call does, so it has no yes: it's answered on the approvals page. */
  partial?: boolean;
  /** The call itself; missing from an older roll, whose card has no yes either. */
  call?: PlatformCall | null;
  /** The space it goes into, when that isn't its turn's ("acme", "your own space"). */
  into?: string | null;
}
export interface PlatformCall {
  /** What it does, in its tool's words ("Run a Redis command"); null for a call roll's tools don't word. */
  does: string | null;
  method: string;
  route: string;
  /** Its path, or its route when the path holds more than names. */
  path: string;
  /** What it sends, its secrets hidden; null when that's nothing, or too long for a card (`size`, in characters). */
  args: unknown;
  size: number;
  /** All that one yes covers, when that's more than the one thing the card names. */
  covers: string | null;
  /** Why a guard asks, and what its yes lets through after this call. */
  because: string | null;
  /** The headers that change what it does; none from an older server. */
  carries?: Carried[] | null;
}
export type RequestKind = "question" | "approval" | "plan" | "approve_run" | "access" | "credential" | "review_ready" | "blocked";
/**
 * A bot's GitHub import (docs/code/bots.md §4.6, §8.7), through its owner's one GitHub connection:
 * kind `approval`, Import / Decline imports and gives the bot access on one yes, with the
 * visibility shown; `answer.github` is what happened. Only the card's person answers it, in their
 * own signed-in session. There's no connect card: an owner with no connection shows its one ask
 * (`OwnerGithub.waiting`) to its admins.
 */
export interface GithubCard {
  action: "import";
  reason: null;
  /** The person the bot asked. */
  owner: string;
  /** The GitHub repository, "owner/name". */
  repo: string | null;
  /** The roll owner it's imported into. */
  into?: string | null;
  name?: string;
  level?: "read" | "write";
  /** An import's visibility, as the yes will make it: show it on the card. */
  visibility?: "private" | "public";
}
export interface BotRequest {
  id: string;
  session: string;
  turn: string | null;
  kind: RequestKind;
  for_user: string | null;
  /** The provider's own request on the bot's thread (`req_…`) this one is: answering it answers the thread. */
  thread_request: string | null;
  /** A bot's change to bots that waits for the person's yes (§4.4); null for every other request. */
  manage: ManageRequest | null;
  /** One change to a sandbox, confirmed by its owner's signed-in admin. */
  sandbox?: "create" | "start" | "stop" | "update" | "delete" | null;
  /**
   * A call on roll's platform that asked its person (§5.14): roll-access's approval (`apr_…`) and
   * what the call is. Its options are `approve` and `decline`; the answer decides the approval as
   * the person (409 `answered` when it was decided elsewhere, 403 `fresh_factor_required` naming the
   * approvals page when it takes a fresh second factor). Its deadline is the approval's own.
   */
  platform?: PlatformAsk | null;
  /** A placement card (§4.5): where the bot's new thing goes. Options are `space:<owner>` (made there,
   * as the person) and `decline`; what it came to is `answer.place`. */
  place?: PlaceRequest | null;
  /** A secret for the person's own profile (§7.9), in their own roll secrets project (by id). The
   * person sets the value themselves (the paste field writes it to roll secrets in their session, or
   * `command` in a terminal); `saved` is refused (409 `not_saved`) until it's there. Roll code never sees it. */
  profile_secret?: ProfileSecretRequest | null;
  /** A connection of the person's own (their Linear: docs/mcp.md, "A person's own connections"): they
   * sign in from the card, and `connected` is refused (409 `not_connected`) until they are. */
  profile_connect?: ProfileConnectRequest | null;
  /** A bot's write to the person's profile, pending until they answer `confirm` (or `decline`). */
  profile_confirm?: { entry: string; kind: "preference" | "note"; by: string } | null;
  /** A bot's GitHub import (§4.6); null for every other request. */
  github: GithubCard | null;
  /** An org from a chat (§4.7): the handle and name it'd have. `create` (with `name` for another
   * handle) makes it as the person, `decline` doesn't; `answer.org` is what came of it. */
  org?: { name: string; display_name: string } | null;
  title: string;
  body: string;
  /** None: the answer is words. */
  options: { id: string; label: string; primary: boolean }[];
  state: "open" | "answered" | "expired" | "withdrawn";
  /** A report question's answer starts `turn`. Null means an older answer never reached the bot.
   * A provider's own question resumes its run and has no such field. */
  answer: {
    option: string | null;
    text: string | null;
    turn?: string | null;
    sandbox?: { id?: string; status?: string; error?: string | null; image_pending?: boolean } | null;
    /** A placement card's outcome: what was made (`{repo: "owner/name"}` or `{bot: "owner/handle"}`), or why nothing was. */
    place?: { made: { repo?: string; bot?: string } | null } | { error: string; code: string | null } | null;
    /** An import's outcome (§4.6). */
    github?: { repo: string; level: "read" | "write"; import?: RepoImport | null } | { error: string; code?: string | null };
    /** An org card's outcome (§4.7): the org made, or why not. */
    org?: { name: string; display_name: string } | { error: string; code?: string | null };
  } | null;
  answered_by: string | null;
  deadline: number | null;
  /** What happens at the deadline: one of its options' ids (`decline`), `default:<id>`, or null. */
  on_deadline: string | null;
  created_at: number;
  answered_at: number | null;
}
/** `BotRequest.manage`: what a bot asks the person to let it do, by handles. */
export interface ManageRequest {
  /** Also `routine.standing` and `routine.confirm` (§5.12), and any a later roll adds: the title and body say those. */
  action: "delete" | "access" | "can_lead" | (string & {});
  /** Why roll couldn't make the change after their yes; absent or null otherwise. */
  error?: string | null;
  /** The bot it would change (its handle when it was asked, once it's gone). */
  bot: string | null;
  /** The bot that asks. */
  by: string | null;
  /** `can_lead`: true to make it lead goals, false to stop; null for the others. */
  lead: boolean | null;
}
/** `BotRequest.place`: what's made, and whether the card asks where (a chat with no place yet) or
 * asks to cross into the other space. */
export interface PlaceRequest {
  /** "the repo notes", "the bot @scribe" */
  what: string;
  ask: boolean;
  /** A repo's: private unless the bot asked otherwise. A bot's: `members` unless it did. */
  visibility: "private" | "members" | "public" | null;
}
/** `BotRequest.profile_connect`: a service roll knows (`linear`) or an MCP server's URL, the
 * connection's name (its tools are `<name>__…`), and how the card names it. */
export interface ProfileConnectRequest {
  service: string | null;
  url: string | null;
  name: string;
  shown: string;
}
export interface ProfileSecretRequest {
  name: string;
  project: string;
  environment: string;
  /** "roll secrets set NAME --project prj_… --env profile" */
  command: string;
}
/** A person's own space or an org's (§4.5), by its roll code owner's name. */
export interface Space {
  kind: "personal" | "org";
  owner: string;
}
/** A person's own profile (§7.9, `GET /v1/code/me/profile`): theirs whatever org they work in. */
export interface Profile {
  /** Loaded into every turn they're the principal of (their own bots always; others' while `other_bots`). */
  preferences: ProfileEntry[];
  /** Read by a bot only in their own chat with it, and only a bot that reads their preferences. */
  notes: ProfileEntry[];
  /** What their own bots learned about their setup, newest learned first: kept with no card, at most 40. */
  facts: ProfileEntry[];
  /** Forgotten in the last week (by them or a bot): `restoreProfileEntry` brings one back. */
  forgotten: (ProfileEntry & { forgotten_at: number })[];
  /** Whether bots that aren't theirs (an org's) read their preferences and notes in their chats. */
  other_bots: boolean;
  /** Their profile's roll secrets project (made on a bot's first secret card), or null. */
  secrets: { project: string; environment: string } | null;
}
export interface ProfileEntry {
  id: string;
  kind: "preference" | "note" | "fact";
  text: string;
  /** Who wrote it: the person, or a bot's turn in their chat (`bot` "owner/handle", null once deleted). */
  source: { kind: "person" } | { kind: "bot"; bot: string | null; turn: string };
  /** A bot wrote it and the person hasn't confirmed it: it loads nowhere until they do. */
  pending: boolean;
  created_at: number;
  updated_at: number;
}
/** `POST …/bots/{handle}/profile`'s answer: waiting on the person (a card to confirm, or to set a secret), or a fact learned at once. */
export type ProfileSaved = { status: "waiting_on_person"; entry?: ProfileEntry; action?: string; approval: BotRequest } | { status: "learned"; entry: ProfileEntry };
/** What a bot's turn reads of its person's profile (`GET …/bots/{handle}/profile`). */
export interface BotProfileRead {
  person: string;
  /** The person's own chat with the bot: the only place it reads anything of theirs. */
  in_chat: boolean;
  preferences: ProfileEntry[];
  preferences_off: boolean;
  /** Null outside the person's own chat; empty (`notes_off`) when it doesn't read their profile. */
  notes: ProfileEntry[] | null;
  notes_off: boolean;
  /** Only to the person's own bot, in a run that's theirs alone and holds nothing untrusted. */
  facts: ProfileEntry[];
  facts_off: boolean;
}
/** One of its options, or words alone (a request with options takes words too). */
export interface RequestAnswer {
  option?: string;
  text?: string | null;
  /** An org card's handle, when the person changed it (§4.7). */
  name?: string;
}

export interface OwnerBotSettings {
  default_credential: "auto" | CredentialMode;
  default_endpoint: string | null;
  unattended: "auto" | "pool" | "gateway" | "endpoint";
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
  /** Agents a worker's turn may run at once, 0 to 4 (2); 0: none (§5.13). */
  agents_per_turn: number;
  /** Orgs: whether the org's bots may make things in a member's own space, for them, on their yes (§4.5). Off by default. */
  personal_work: boolean;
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
 * An org's pool: a proxy on one of its machines whose `config.toml` has `[pool]`, or on one of
 * its sandboxes whose daemon carries the image's pinned proxy (otherwise 400 `pool_sandbox`). The
 * org's other machines reach it through a port the relay forwards (docs/code/bots.md §6.3).
 */
export interface Pool {
  state: "creating" | "ready" | "unreachable" | "removing";
  /** `id`: the host's machine (a sandbox's too). */
  host: { kind: "machine" | "sandbox"; id: string; label: string };
  proxy_version: string;
  /** `bots_and_members`: an admin can also put the org's machines on it (`machines`). */
  pool_for: "bots" | "bots_and_members";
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
  /** The org's machines on it (an admin's: empty to others). */
  machines: PoolMachine[];
  created_by: string;
  created_at: number;
  updated_at: number;
}
/** One of the org's machines on its pool: a forwarded port and the `roll-pool` endpoint at it. */
export interface PoolMachine {
  machine: string;
  name: string;
  /** The providers the endpoint serves. */
  providers: string[];
  joined_at: number;
  /** The last join or leave that failed, and why. */
  error: string | null;
}
/** `POST …/bots/pool/machines`: unset `providers` is its Claude Code and Codex. */
export interface PoolJoin {
  machine: string;
  providers?: string[];
}
export interface PoolCreate {
  /** A sandbox by its own id (`sbx_…`) or its machine's. */
  host: { kind: "machine" | "sandbox"; id: string };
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
  /** A bot's: its handle and owner; a person's own bot outside their own space (§4.7) is only `via`, its person ("@ana's bot", nothing to open). */
  author: { kind: "person"; user: string; name: string } | { kind: "bot"; bot: string; handle: string; owner: string; via?: string };
  body: string;
  tracking: boolean;
  /** What each acknowledgement started: tie it to its session and turn by id. */
  /** A person's own bot outside their own space (§4.7) acks as `via` only, with no session to open. */
  acks: { bot: string; handle: string; session: string | null; turn: string | null; at: number; via?: string }[];
  created_at: number;
  edited_at: number | null;
  /** Reads and a post's answer: its author couldn't push to the repo when they wrote it, or can't now. */
  outside?: boolean;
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
/** A person's day (UTC) across their owner and orgs: the running goals they can read and the sessions that moved. */
export interface Digest {
  date: string;
  goals: { owner: string; work: WorkRef & { repo: string }; done: number; total: number; blocked: WorkRef[]; needs: { user: string; count: number }[]; usd: number }[];
  sessions: SessionSummary[];
}

// ── a session's live work and work log (http-api.md, Bots: `SessionLive`, `WorkLog`) ──

/**
 * A step of the live turn, as the tracking comment and the session row show it: one tool call,
 * named by kind, with the argument to show (a path, a command) and what it came to. It comes from
 * the home's mirror, so it's gone when the mirror forgets the run. Verbs come from `kind`
 * (`bot-state.ts`), never from the server, so present and past tense always agree.
 */
export type StepKind = "read" | "search" | "edit" | "command" | "test" | "push" | "comment" | "review" | "web" | "roll" | "other" | NoteKind;
/** A work log's notes (never `SessionLive.step`): what it thought and what it said between steps, their first lines. */
export type NoteKind = "think" | "said";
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
  /** The agents its turn started (§5.13), from the mirror. */
  agents: LiveAgent[];
}
/** An agent a bot's turn started: its thread on the agents surface. */
export interface LiveAgent {
  thread: string;
  title: string;
  state: "running" | "waiting" | "done" | "failed" | "stopped";
}
/**
 * One of `Session.logs`: a turn's work log, the steps the work log and a finished tracking comment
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
/** A whole session from a read or event. Only the viewer's chat carries its private summary. */
export type SessionView = Session & { summary?: ChatSummary | null };

/** The mention list's row (`GET /v1/code/repos/{owner}/{repo}/mentionable`). */
export type MentionOption = Mentionable;

/** One revision of a bot's instructions with its text (`GET …/instructions/{rev}`). */
export interface InstructionsRevision {
  rev: number;
  text: string;
  edited_by: string;
  created_at: number;
}

/**
 * What the New bot form and the credential picker may choose from, for one owner, in one read
 * (`GET …/bots/options`): the owner's machines and, when this server runs them, a sandbox (whose
 * providers aren't known until it's made: its list is empty), each with its providers' sign-in
 * state and models (a sandbox lists the CLIs its image carries, `auth: "missing"` and no models
 * until it's made); the endpoints by name (never a key); and the repos the caller can grant.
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
 * 3 times (the 4th opens a `blocked` request for the goal's approver). The goal's tracking comment
 * carries roll's card of it on top (server-written).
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
 * Something a bot is asked on a schedule (§5.1): a cron line in a time zone, on or off, when it
 * runs next. Each run (a firing or Run now) is one unattended turn in its maker's chat with the bot,
 * acting within the rights of its maker (`created_by`, the last to set it up or edit it) now; when
 * they can no longer manage the bot it turns itself off and `note` says why. The server works out
 * `next_run_at`; the dashboard never evaluates cron itself.
 */
export interface ScheduledAsk {
  id: string;
  bot: string;
  message: string;
  cron: string;
  timezone: string;
  enabled: boolean;
  /** Runs once (at its cron's minute, UTC), then turns itself off ("Ran once."). */
  once: boolean;
  /** Checked before the model runs; a firing whose check fails asks nothing (`note` says why). */
  only_if: RoutineCondition | null;
  /** The repo its turns check out (`owner/name`); null: the chat's best repo (§2.1). */
  repo: string | null;
  /** Its maker's yes, given in advance, to these actions in its runs (§5.12): never production, a protected environment, a delete or a reveal. */
  standing: StandingApproval[];
  /** Its last run ended waiting on this card (§5.12, "Parked asks"): its next firings skip until it's answered. Only its maker and the bot's admins see it. */
  waiting: { on: string; request: string; what: string } | null;
  /** Changed by a token that read outside text: paused, its standing approvals off, until its person confirms it (`confirm: true`). */
  untrusted: { what: string } | null;
  /** A bot's turn's change: the cards it opened for its person (approvals in advance, a confirmation). */
  asked?: BotRequest[];
  /** A change by a new maker: the standing approvals another person gave, gone. */
  dropped?: string[];
  /** Unix seconds; null while it's off. */
  next_run_at: number | null;
  /** The last run: when, its maker's chat and how it went. */
  last: { at: number; session: string; display: DisplayState } | null;
  /** Why it turned itself off; null otherwise. */
  note: string | null;
  created_by: string;
  created_at: number;
  updated_at: number;
  /** Bumped by every change: `editSchedule` sends the one it showed, and a routine changed since is 409 `stale`. */
  rev?: number;
  /** The flow guard's marks it keeps for good, because a token that had read outside text or
   * private data made or changed it (docs/mcp.md, "Hand-offs carry the marks"): each run starts
   * with them. Saving it in the person's session clears them. Null when it keeps none. */
  flow_marks?: { untrusted: string | null; private: string | null; why: string } | null;
}
/**
 * `default_branch_moved`: the repo's default branch moved since the last run; `open_changes`: it has
 * open changes; `service_failing`: that roll apps environment's `attention` holds `crash_loop` or
 * `deploy_failed`, read as the routine's maker (a healthy night runs no model).
 */
export type RoutineCondition = "default_branch_moved" | "open_changes" | { kind: "service_failing"; service: string; environment: string };
/**
 * A routine's standing approval (docs/code/bots.md §5.12): its maker's yes, given in advance in
 * their session, to the service's own deploy to this environment (landed code, the settings
 * what's live went live with), within their rights at each request. Never a rule: nothing else
 * the run does there. Production, an environment that asks for approvals and a preview's are
 * refused (400 `not_standing`).
 */
export interface StandingApproval {
  id: string;
  action: "deploy";
  service: string;
  /** The service's name when it was given, for the card. */
  service_name: string;
  /** The project it's in: two may each have a service of that name. Null on one given before roll kept it. */
  project_name?: string | null;
  environment: string;
  /** Who gave it and when (Unix seconds). */
  by: string;
  at: number;
}
export interface StandingApprovalInput {
  action: "deploy";
  /** The service's id. */
  service: string;
  environment: string;
}
/** `cron` or `at`; at most 20 a bot, 5 of them one person's (409 `too_many`). */
export interface ScheduledAskInput {
  message: string;
  /** Five fields. Two firings under 15 minutes apart: 400 `too_often`. */
  cron?: string;
  /** Unix seconds, at least a minute ahead: once, at that minute. */
  at?: number;
  only_if?: RoutineCondition | null;
  /** `owner/name`; the bot must reach it for the routine's maker (400 `no_access`); null clears it. */
  repo?: string | null;
  /** Replaces the list (at most 5). Adding one takes its person's signed-in session (403 `needs_session`); a bot's turn opens a card instead. */
  standing?: StandingApprovalInput[];
  /** PATCH, in its person's session: confirm a change made after reading outside text. */
  confirm?: boolean;
  /** PATCH: the revision these words were written over; 409 `stale` when it changed since. A paused routine's person saving words of their own over it, in their session, confirms it. */
  rev?: number;
  /** IANA; "UTC" when absent. */
  timezone?: string;
  /** On when absent. */
  enabled?: boolean;
}

/** A bot as `/dashboard/bots` and its page read it. */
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
/** Where a session's subject is on the site: a pull request's or an issue's page; null for a chat. */
export function subjectHref(s: Pick<Subject, "kind" | "repo" | "number">): string | null {
  if (!s.repo || s.number === null || (s.kind !== "change" && s.kind !== "work")) return null;
  return `/${s.repo}/${s.kind === "change" ? "changes" : "work"}/${s.number}`;
}
/** What a subject is called: its title, or "Chat" / "Untitled" when it has none. */
export function subjectTitle(s: Pick<Subject, "kind" | "title">): string {
  if (s.title.trim()) return s.title;
  return s.kind === "chat" ? "Chat" : "Untitled";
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
    /** A person's own comment, changed (its mentions aren't read again) or deleted (its author, or the repo's admins). */
    editComment: (s: { kind: "change" | "work"; id: string }, comment: string, body: string) => send<Comment>("PATCH", `${subjectBase(s)}/comments/${e(comment)}`, { body }),
    deleteComment: (s: { kind: "change" | "work"; id: string }, comment: string) => send<null>("DELETE", `${subjectBase(s)}/comments/${e(comment)}`),
    /** Every bot session on a subject, whole (turns, requests, the tracking comment's id). */
    sessions: (s: { kind: "change" | "work"; id: string }) => list<Session>(`${subjectBase(s)}/bot-sessions`),
    session: (owner: string, handle: string, id: string) => get<SessionView>(`${botBase(owner, handle)}/sessions/${e(id)}`),
    /** A 409 answer_required means the run is waiting for an answer by request id. */
    message: (owner: string, handle: string, id: string, body: { message: string; model?: string | null; key: string }) =>
      send<Turn>("POST", `${botBase(owner, handle)}/sessions/${e(id)}/messages`, body),
    stop: (owner: string, handle: string, id: string) => send<Session>("POST", `${botBase(owner, handle)}/sessions/${e(id)}/stop`, {}),
    answer: (owner: string, request: string, body: RequestAnswer) => send<BotRequest>("POST", `/v1/code/agents/${e(owner)}/bots/requests/${e(request)}/answer`, body),

    /**
     * Who the mention list offers in a repo (at most 20, narrowed by `q`): the bots whose work the
     * caller's mention would start, then people. Null where this roll has no bots.
     */
    mentionable: (repo: string, q: string) => list<MentionOption>(`/v1/code/repos/${repo.split("/").map(e).join("/")}/mentionable?q=${e(q)}`),
    /** Set or clear an issue's delegate (a bot's id); the person stays its assignee. */
    delegate: (work: string, bot: string | null) => send<unknown>("PATCH", `/v1/code/work/${e(work)}`, { delegate: bot }),
    /** Set or clear the person who answers for an issue (a name that can read the repo); the delegate stays. */
    assign: (work: string, person: string | null) => send<unknown>("PATCH", `/v1/code/work/${e(work)}`, { assignee: person }),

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
    /** A copy in another owner the viewer manages too (docs/code/bots.md §2.4): the original stays. */
    copy: (owner: string, handle: string, to: string) => send<Bot>("POST", `${botBase(owner, handle)}/copy`, { to }),
    /** Admins, and a personal bot's person: new turns hold (`paused`); a running one finishes. */
    pause: (owner: string, handle: string) => send<Bot>("POST", `${botBase(owner, handle)}/pause`, {}),
    /** As `pause`: held turns look again at once. */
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
    confirmMemory: (owner: string, handle: string, id: string, ownerWide: boolean) => send<MemoryEntry>("POST", `${botBase(owner, handle)}/memory/${e(id)}/confirm`, { owner_wide: ownerWide }),
    access: (owner: string, handle: string) => get<BotAccessSettings>(`${botBase(owner, handle)}/access?view=settings`),
    setAccess: (owner: string, handle: string, access: BotAccessInput) => send<BotAccess[]>("PUT", `${botBase(owner, handle)}/access`, access),
    usage: (owner: string, handle: string, month?: string) => get<BotUsage>(`${botBase(owner, handle)}/usage${month ? `?month=${e(month)}` : ""}`),
    days: (owner: string) => get<BotsDays>(`/v1/code/agents/${e(owner)}/bots/usage`),
    audit: (owner: string, handle: string, before?: number) => get<AuditEntry[]>(`${botBase(owner, handle)}/audit${before ? `?before=${before}` : ""}`),
    /** Its work: sessions on changes and issues, newest first (a chat is never here). */
    /** Its work, newest first, 50 a page: `before` is the last row's `updated_at`. */
    botSessions: (owner: string, handle: string, open = false, before?: number) => {
      const q = [open ? "open=1" : "", before != null ? `before=${before}` : ""].filter(Boolean).join("&");
      return list<SessionSummary>(`${botBase(owner, handle)}/sessions${q ? `?${q}` : ""}`);
    },
    /** A session on a change or an issue. */
    startSession: (owner: string, handle: string, body: SessionCreate) => send<SessionView>("POST", `${botBase(owner, handle)}/sessions`, body),
    /** The caller's one chat with it: the newest `limit` turns before the turn `before` (its `seq`). */
    chat: (owner: string, handle: string, before?: number | null, limit?: number) => {
      const q = [before != null ? `before=${before}` : "", limit ? `limit=${limit}` : ""].filter(Boolean).join("&");
      return get<Chat>(`${botBase(owner, handle)}/chat${q ? `?${q}` : ""}`);
    },
    /** A steer while their turn runs, else a new turn. On 409 answer_required keep the draft and show the question. */
    say: (owner: string, handle: string, body: { message: string; key: string; model?: string | null }) => send<Turn>("POST", `${botBase(owner, handle)}/chat`, body),
    /** Stop the caller's turn under way and what's queued behind it; the chat stays. */
    stopChat: (owner: string, handle: string) => send<Chat>("POST", `${botBase(owner, handle)}/chat/stop`, {}),
    /** The next turn starts a new conversation (a `fresh` marker); nothing is deleted. */
    freshChat: (owner: string, handle: string) => send<Chat>("POST", `${botBase(owner, handle)}/chat/fresh`, {}),
    /** The caller has read their chat up to now. */
    readChat: (owner: string, handle: string) => send<null>("POST", `${botBase(owner, handle)}/chat/read`, {}),
    /** A bot's scheduled asks, oldest first (members read; admins, as people, make and change them). */
    schedules: (owner: string, handle: string) => list<ScheduledAsk>(`${botBase(owner, handle)}/schedules`),
    addSchedule: (owner: string, handle: string, body: ScheduledAskInput) => send<ScheduledAsk>("POST", `${botBase(owner, handle)}/schedules`, body),
    editSchedule: (owner: string, handle: string, id: string, body: Partial<ScheduledAskInput>) => send<ScheduledAsk>("PATCH", `${botBase(owner, handle)}/schedules/${e(id)}`, body),
    removeSchedule: (owner: string, handle: string, id: string) => send<null>("DELETE", `${botBase(owner, handle)}/schedules/${e(id)}`),
    /** Undo a turn's receipt (the person it worked for, or an admin): 409 `undone` the second time. */
    undoAction: (owner: string, handle: string, id: string) => send<BotAction>("POST", `${botBase(owner, handle)}/actions/${e(id)}/undo`, {}),

    /** The signed-in person's own profile (§7.9); writes are their session's. */
    profile: () => get<Profile>("/v1/code/me/profile"),
    addProfileEntry: (kind: ProfileEntry["kind"], text: string) => send<ProfileEntry>("POST", "/v1/code/me/profile", { kind, text }),
    editProfileEntry: (id: string, text: string) => send<ProfileEntry>("PATCH", `/v1/code/me/profile/${e(id)}`, { text }),
    /** Kept a week in `Profile.forgotten`, restorable. */
    forgetProfileEntry: (id: string) => send<null>("DELETE", `/v1/code/me/profile/${e(id)}`),
    /** Every fact their bots learned, gone for good (their session). */
    forgetProfileFacts: () => send<null>("DELETE", "/v1/code/me/profile?kind=fact"),
    /** Back as it was, within the week (session only). */
    restoreProfileEntry: (id: string) => send<ProfileEntry>("POST", `/v1/code/me/profile/${e(id)}/restore`, {}),
    /** Keep what a bot wrote for them (session only): it loads from now on. */
    confirmProfileEntry: (id: string) => send<ProfileEntry>("POST", `/v1/code/me/profile/${e(id)}/confirm`, {}),
    setProfileSettings: (settings: { other_bots: boolean }) => send<Profile>("PUT", "/v1/code/me/profile/settings", settings),
    /** Runs it now: a turn in its maker's chat. */
    runSchedule: (owner: string, handle: string, id: string) => send<Turn>("POST", `${botBase(owner, handle)}/schedules/${e(id)}/run`, { key: newKey() }),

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
    joinPool: (org: string, body: PoolJoin) => send<Pool>("POST", `/v1/code/agents/${e(org)}/bots/pool/machines`, body),
    leavePool: (org: string, machine: string) => send<Pool>("DELETE", `/v1/code/agents/${e(org)}/bots/pool/machines/${e(machine)}`),
    startSignin: (org: string, provider: string) => send<PoolSignin>("POST", `/v1/code/agents/${e(org)}/bots/pool/signins`, { provider }),
    signin: (org: string, id: string) => get<PoolSignin>(`/v1/code/agents/${e(org)}/bots/pool/signins/${e(id)}`),
    finishSignin: (org: string, id: string, body: PoolSigninFinish) => send<PoolSignin>("POST", `/v1/code/agents/${e(org)}/bots/pool/signins/${e(id)}/finish`, body),
    cancelSignin: (org: string, id: string) => send<null>("DELETE", `/v1/code/agents/${e(org)}/bots/pool/signins/${e(id)}`),
    patchAccount: (org: string, id: string, body: PoolAccountPatch) => send<PoolAccount>("PATCH", `/v1/code/agents/${e(org)}/bots/pool/accounts/${e(id)}`, body),
    removeAccount: (org: string, id: string) => send<null>("DELETE", `/v1/code/agents/${e(org)}/bots/pool/accounts/${e(id)}`),

    /** The viewer's Needs you across every owner, newest first (at most 200); null where this roll has no bots. */
    inbox: () => list<InboxItem>("/v1/code/bots/inbox"),
    /** The viewer's day (UTC; today without a date): running goals they can read and the sessions that moved. */
    digest: (date?: string) => get<Digest>(`/v1/code/bots/digest${date ? `?date=${e(date)}` : ""}`),
    goal: (work: string) => get<Goal>(`/v1/code/work/${e(work)}/goal`),
    plan: (work: string) => get<Plan>(`/v1/code/work/${e(work)}/plan`),
    approvePlan: (work: string, rev: number) => send<Plan>("POST", `/v1/code/work/${e(work)}/plan/approve`, { rev }),
  };
}

/** roll bots from the browser, as the viewer. */
export const viewerBots = createBotsApi(ROLL_API, getToken);

/** An idempotency key for a POST that starts work (§8.5). */
export const newKey = () => (typeof crypto !== "undefined" && "randomUUID" in crypto ? crypto.randomUUID() : `k${Date.now().toString(36)}${Math.random().toString(36).slice(2)}`);
