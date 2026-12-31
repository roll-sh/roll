import type { Chat, LiveStep, PlanItem, Turn } from "@/lib/bots-api";
import type { ResourceKind } from "@/lib/workspace-api";

/**
 * What the home page's first screen builds: what's said to each bot, what it builds and where that
 * stands on the project's canvas. The live canvas (stage.tsx) and the pictures that stand in for it
 * (scripts/marketing-shots/orders.mjs) are both made from this, so one is the other's still. Only types
 * are imported: the script reads this file as it is.
 */

/** The steps: at work on the first four, then online, then asleep. */
export const [WRITE, CONNECT, TRY, DEPLOY, LIVE, ASLEEP] = [0, 1, 2, 3, 4, 5] as const;

/** The dashboard's window as it's drawn: a page beside its bot's chat, the sidebar hidden. */
export const FRAME = { width: 1512, height: 756, chat: 340 };
/** The page's canvas in it. */
export const CANVAS = { x: 9, y: 54, w: 1146, h: 693 };

export type Seat = 0 | 1 | 2;
export type Piece = {
  /** Also its bucket's name, and the last part of its card's key. */
  ref: string;
  kind: ResourceKind;
  name: string;
  /** Where its card is, as the workspace keeps it. */
  at: readonly [x: number, y: number];
  /** Which of the three lets it down. */
  by: Seat;
  uses: readonly string[];
};
/** What's in them: they only ever get more. */
export type Holds = { keys: number; stored: number; connections: number; photos: number; documents: number };
export type Story = {
  bot: string;
  seat: Seat;
  project: string;
  icon: { kind: "emoji"; emoji: string; color: string } | null;
  message: string;
  plan: readonly string[];
  /** What it does for each of those. */
  work: readonly (readonly [kind: LiveStep["kind"], arg: string])[];
  passed: string;
  reply: string;
  address: string;
  /** The app first: it's there from the start, and the rest with the second step. */
  pieces: readonly Piece[];
  view: { x: number; y: number; k: number };
  /** After its test, and with its visitors on it. */
  tried: Holds;
  busy: Holds;
};

const MB = 1024 ** 2;
export const NEW: Holds = { keys: 0, stored: 7.4 * MB, connections: 0, photos: 48, documents: 48 };
const web = (at: Piece["at"], by: Seat, uses: readonly string[]): Piece => ({ ref: "svc_web", kind: "service", name: "web", at, by, uses });

export const STORIES: Record<"list" | "shop" | "quiz", Story> = {
  shop: {
    bot: "nova", seat: 1, project: "shop", icon: null,
    message: "Make me a shop for my lamps.",
    plan: ["Write the shop", "Add a database, search and photos", "Buy a lamp to try it", "Put it online"],
    work: [["edit", "app/lamp/page.tsx"], ["edit", "roll.toml"], ["test", "pnpm test checkout"], ["command", "roll up"]],
    passed: "12 passed",
    reply: "**Your shop is open** at [web-shop.up.roll.site](https://web-shop.up.roll.site).\n\nI bought a lamp to check. The order is in Postgres, the cart is in Redis and the photos are in the photos bucket.",
    address: "web-shop.up.roll.site",
    pieces: [
      web([300, 22.4], 1, ["proj_main", "rdb_cache", "sc_catalog", "photos"]),
      { ref: "proj_main", kind: "postgres", name: "orders", at: [600, 0], by: 2, uses: [] },
      { ref: "sc_catalog", kind: "search", name: "lamps", at: [0, 0], by: 0, uses: [] },
      { ref: "photos", kind: "bucket", name: "photos", at: [0, 224], by: 0, uses: [] },
      { ref: "rdb_cache", kind: "redis", name: "carts", at: [600, 224], by: 2, uses: [] },
    ],
    view: { x: -541, y: -286, k: 1.02 },
    tried: { ...NEW, keys: 1, stored: 7.5 * MB, connections: 1 },
    busy: { ...NEW, keys: 214, stored: 8.9 * MB, connections: 12 },
  },
  list: {
    bot: "pip", seat: 0, project: "bakery", icon: { kind: "emoji", emoji: "🥐", color: "amber" },
    message: "I’m opening a bakery. Make me a waiting list.",
    plan: ["Write the page", "Add somewhere to keep the names", "Put my own name on it", "Put it online"],
    work: [["edit", "app/page.tsx"], ["edit", "roll.toml"], ["test", "pnpm test signup"], ["command", "roll up"]],
    passed: "5 passed",
    reply: "**Your list is open** at [web-bakery.up.roll.site](https://web-bakery.up.roll.site).\n\nI put my own name on it to check. The names are in Redis.",
    address: "web-bakery.up.roll.site",
    pieces: [
      web([0, 0], 0, ["rdb_cache"]),
      { ref: "rdb_cache", kind: "redis", name: "names", at: [360, 0], by: 2, uses: [] },
    ],
    view: { x: -551, y: -250, k: 1.45 },
    tried: { ...NEW, keys: 1 },
    busy: { ...NEW, keys: 312 },
  },
  quiz: {
    bot: "kit", seat: 2, project: "quiz", icon: { kind: "emoji", emoji: "🎲", color: "violet" },
    message: "Make a quiz for Friday night, with live scores.",
    plan: ["Write the quiz", "Add the live scores", "Play a round", "Put it online"],
    work: [["edit", "app/round.tsx"], ["edit", "roll.toml"], ["test", "pnpm test round"], ["command", "roll up"]],
    passed: "9 passed",
    reply: "**Your quiz is ready** at [web-quiz.up.roll.site](https://web-quiz.up.roll.site).\n\nI played a round against myself to check. The scores are in Redis, and everybody sees them change.",
    address: "web-quiz.up.roll.site",
    pieces: [
      web([0, 89.6], 2, ["svc_api"]),
      { ref: "svc_api", kind: "service", name: "live", at: [360, 0], by: 1, uses: ["rdb_cache"] },
      { ref: "rdb_cache", kind: "redis", name: "scores", at: [360, 179.2], by: 2, uses: [] },
    ],
    view: { x: -532, y: -280, k: 1.4 },
    tried: { ...NEW, keys: 6 },
    busy: { ...NEW, keys: 87 },
  },
};
export type StoryId = keyof typeof STORIES;

/** What's in them once `step` is over. */
export const holdsAt = (s: Story, step: number): Holds => (step < TRY ? NEW : step < LIVE ? s.tried : s.busy);

/** How many seconds into it each part of the plan was done. */
const DONE = [6 * 60, 9 * 60, 12 * 60, 14 * 60];
/** How long the bot has been at it, `part` of the way through a step. */
export const elapsed = (step: number, part: number) => {
  if (step >= LIVE) return DONE[DEPLOY];
  const from = step ? DONE[step - 1] : 0;
  return from + (DONE[step] - from) * part;
};

const asked = { origin: "chat", asked_by: "ada", principal: "ada", attended: true, relayed_by: null, root_turn: null, exchanges: [], actions: [], agents: [], model: null, reason: null, reason_text: null, resume_at: null, credential: null, home: null, thread_id: "thr_1", run_id: "run_1", loaded: { instructions_rev: 1, memory: [], repo_files: [], skipped: [] }, usage: { tokens: 0, minutes: 0, usd: null, input: 0, output: 0, cache_read: 0 }, report: null, steers: [] } as const;

/**
 * The person's chat with the bot at a step, as the API answers it. `took`: how long it has been at it,
 * in seconds; `said`: as much of its answer as is there; `begun`: it has its plan.
 */
export function chatAt(s: Story, step: number, now: number, { took, said = step >= LIVE ? s.reply : null, over = step >= LIVE, begun = true }: { took: number; said?: string | null; over?: boolean; begun?: boolean }): Chat {
  const start = now - Math.round(took);
  const plan: PlanItem[] = begun ? s.plan.map((text, i) => ({ text, status: i < step ? "completed" : i === step ? "in_progress" : "pending" })) : [];
  const steps: LiveStep[] = begun
    ? s.work.slice(0, step + 1).map(([kind, arg], i) => ({
        id: `st_${i}`, kind, arg, count: null, output: null, lines: null,
        status: i === step ? "running" : "done",
        started_at: start + (DONE[i - 1] ?? 0) + 4,
        ended_at: i === step ? null : start + DONE[i],
        result: i === TRY && i < step ? s.passed : null,
      }))
    : [];
  const display = over ? "done" : begun ? "working" : "thinking";
  const turn = { ...asked, id: "btn_1", session: "bss_1", seq: 1, message: s.message, reply: said, state: over ? "done" : "running", created_at: start, started_at: start, ended_at: over ? now : null } as unknown as Turn;
  return {
    id: "bss_1", bot: `bot_${s.bot}`, handle: s.bot, owner: "acme",
    subject: { kind: "chat", id: null, title: "Chat", repo: null, number: null },
    open: true, ended: null, display, waiting_for: null, held: null, halted: null, branch: null, change_id: null, turn_count: 1, started_by: "ada",
    created_at: start, updated_at: now, tracking: null, thread_id: "thr_1",
    turns: [turn], requests: [],
    live: over ? null : { step: steps.at(-1)?.status === "running" ? steps.at(-1)! : null, plan, agents: [] },
    logs: [{ turn: "btn_1", plan, steps, activity_at: now }],
    summary: { id: "bss_1", display, active: !over, updated_at: now, last: { text: said ?? s.message, at: now, from: over ? "bot" : "me", by: null }, unread: 0 },
    older: null, fresh: [], read_at: now,
  } as unknown as Chat;
}
