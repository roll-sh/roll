/**
 * roll bots' records for tests (docs/code/bots.md §10.6), each a valid record with what a test
 * changes passed in. Times are Unix seconds around `T0`.
 */
import type { BotRequest, Comment, GoalChild, LiveStep, MentionOption, PlanItem, PublicBot, SessionLive, SessionView, Turn, TurnCredential, WorkLog } from "@/lib/bots-api";

export const T0 = 1_796_600_000;

export const credential = (over: Partial<TurnCredential> = {}): TurnCredential => ({
  mode: "pool",
  decided_by: "owner.default_credential",
  label: "the org's pool",
  provider: "claude",
  endpoint_id: null,
  plan_of: null,
  pool_account: null,
  ...over,
});

export const turn = (over: Partial<Turn> = {}): Turn => ({
  id: "btn_1",
  session: "bss_1",
  seq: 1,
  origin: "mention",
  asked_by: "ada",
  principal: "ada",
  attended: true,
  message: "@rev the retry test is flaky, can you look?",
  relayed_by: null,
  root_turn: null,
  exchanges: [],
  actions: [],
  agents: [],
  model: null,
  state: "running",
  reason: null,
  reason_text: null,
  resume_at: null,
  credential: credential(),
  home: { kind: "sandbox", id: null, size: "small", label: "A private sandbox (small)" },
  thread_id: "thr_1",
  run_id: "run_1",
  loaded: { instructions_rev: 1, memory: [], repo_files: [], skipped: [] },
  usage: { tokens: 0, minutes: 0, usd: null, input: 0, output: 0, cache_read: 0 },
  report: null,
  reply: null,
  steers: [],
  created_at: T0,
  started_at: T0 + 1,
  ended_at: null,
  ...over,
});

export const request = (over: Partial<BotRequest> = {}): BotRequest => ({
  id: "brq_1",
  session: "bss_1",
  turn: "btn_1",
  kind: "question",
  for_user: "ada",
  thread_request: null,
  manage: null,
  github: null,
  title: "Keep the old retry helper?",
  body: "Two tests still import it.",
  options: [
    { id: "keep", label: "Keep it", primary: true },
    { id: "drop", label: "Drop it", primary: false },
  ],
  state: "open",
  answer: null,
  answered_by: null,
  deadline: null,
  on_deadline: null,
  created_at: T0 + 30,
  answered_at: null,
  ...over,
});

export const step = (over: Partial<LiveStep> = {}): LiveStep => ({
  id: "st_1",
  kind: "read",
  arg: "src/retry.ts",
  count: null,
  result: null,
  status: "done",
  started_at: T0 + 2,
  ended_at: T0 + 3,
  output: null,
  lines: null,
  ...over,
});

export const liveOf = (step: LiveStep | null, plan: PlanItem[] = [], agents: SessionLive["agents"] = []): SessionLive => ({ step, plan, agents });
export const logOf = (steps: LiveStep[], over: Partial<WorkLog> = {}): WorkLog => ({ turn: "btn_1", plan: [], steps, activity_at: T0 + 5, ...over });

export const session = (over: Partial<SessionView> = {}): SessionView => ({
  id: "bss_1",
  bot: "bot_rev",
  handle: "rev",
  owner: "acme",
  subject: { kind: "change", id: "chg_1", repo: "acme/web", number: 12, title: "Retry flaky uploads" },
  open: true,
  ended: null,
  display: "thinking",
  waiting_for: null,
  held: null,
  halted: null,
  branch: null,
  change_id: null,
  turn_count: 1,
  started_by: "ada",
  created_at: T0,
  updated_at: T0,
  tracking: "cmt_2",
  thread_id: "thr_1",
  turns: [turn()],
  requests: [],
  live: liveOf(null),
  logs: [],
  ...over,
});

export const comment = (over: Partial<Comment> = {}): Comment => ({
  id: "cmt_1",
  subject: { kind: "change", id: "chg_1", repo: "acme/web" },
  author: { kind: "person", user: "ada", name: "ada" },
  body: "@rev the retry test is flaky, can you look?",
  tracking: false,
  acks: [],
  created_at: T0,
  edited_at: null,
  ...over,
});

export const publicBot = (over: Partial<PublicBot> = {}): PublicBot => ({
  id: "bot_rev",
  owner: "acme",
  handle: "rev",
  display_name: "Rev",
  role: "Reviews pull requests and fixes flaky tests",
  avatar: { kind: "generated", seed: null, color: null },
  can_lead: false,
  personal: false,
  made_by: "ada",
  provider: "claude",
  model: "claude-opus-5-5",
  home: { kind: "sandbox", label: "its own sandbox" },
  display: "done",
  stats: { sessions: 0, done: 0, changes: 0, last_at: null },
  created_at: T0 - 86_400 * 30,
  ...over,
});

export const mentionable = (over: Partial<MentionOption> = {}): MentionOption => ({
  kind: "bot",
  name: "rev",
  display_name: "Rev",
  avatar: { kind: "generated", seed: null, color: null },
  hold: null,
  id: "bot_rev",
  owner: "acme",
  role: "Reviews pull requests",
  busy: 0,
  ...over,
});

export const goalChild = (number: number, handle: string, over: Partial<GoalChild> = {}): GoalChild => ({
  work: { id: `wi_${number}`, number, title: `Part ${number}`, state: "open", outside: false },
  bot: publicBot({ id: `bot_${handle}`, handle }),
  display: "working",
  session: null,
  blocked_by: [],
  after: over.blocked_by ?? [],
  change: null,
  digest: `@${handle} is on it.`,
  done: false,
  usd: 0,
  started_at: T0,
  ended_at: null,
  quiet_since: null,
  ...over,
});
