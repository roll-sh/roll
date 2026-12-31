import type { Chat } from "@/lib/bots-api";
import type { Look } from "@/lib/look";
import { formatBytes } from "@/lib/roll-api";
import type { ResourceView } from "@/lib/workspace-resources";
import { saysOf, type Says } from "../../workspace/canvas/facts";
import type { Edge, Point, Positions } from "../../workspace/canvas/geometry";
import { drawnAt } from "../../workspace/canvas/place";
import { ASLEEP, CANVAS, chatAt, CONNECT, DEPLOY, elapsed, LIVE, NEW, STORIES, TRY, WRITE, type Holds, type Piece, type Story, type StoryId } from "./story";

/**
 * What's on the live canvas at a moment of a step: everything that's said, counted or there, from the
 * step and how many seconds into it. How it moves there is motion.ts's. The end of every step is what its
 * picture shows, so the live canvas can take over from it at any of them.
 */

/** What somebody on the website has the app fetch or keep, on its way along a line. `since`: when it set off, in seconds of the step. */
export type Send = { id: string; edge: string; since: number };
export type Scene = {
  id: StoryId;
  step: number;
  story: Story;
  cards: Says[];
  at: Positions;
  /** By the card it comes from and the one it goes to. */
  lines: Edge[];
  sends: Send[];
  /** In the message box, not sent yet. */
  typed: string;
  chat: Chat | null;
  busy: boolean;
  /** Nobody is there: it dims. */
  dims: boolean;
  /** Where the pointer is, in the window; how often it has clicked in this step, and the card it clicked on. */
  pointer: Point;
  clicks: number;
  clicked: string | null;
  /** What a window too narrow for all of it looks at. */
  focus: Point;
};

const MINUTE = 60_000;
const facts = { meta: "", facts: [] };
export const keyOf = (p: Pick<Piece, "kind" | "ref">) => `${p.kind}:${p.ref}`;

/** The pointer goes to a place, clicks, and the card is there. How long it takes over there, and until the next click. */
const REACH = 0.75;
const APART = 1.15;
const SHOWS = 0.1;
/** How long after that its line is drawn. */
const JOINS = 0.4;
/** When each of a step's pieces is clicked in. */
const APP_AT = 2.9;
const restAt = (i: number) => 0.9 + (i - 1) * APART;

/** What people do on the website, one after the other: which of the app's lines each goes along. */
const COME: Record<StoryId, readonly string[]> = {
  shop: ["sc_catalog", "rdb_cache", "proj_main", "photos"],
  list: ["rdb_cache", "rdb_cache", "rdb_cache"],
  quiz: ["svc_api", "svc_api"],
};
/** How long one is on a line, and until the next. */
export const SENT = 0.95;
const GAP = 0.35;

/** How long a step takes, live. Whoever picked it has longer to look at what they got. */
export function secondsOf(id: StoryId, step: number, theirs: boolean) {
  const n = STORIES[id].pieces.length;
  if (step === WRITE) return 4.6;
  if (step === CONNECT) return restAt(n - 1) + 1.7;
  if (step === TRY) return id === "list" ? 3 : 4;
  if (step === DEPLOY) return 3.2;
  if (step === LIVE) return theirs ? 12 : 8;
  return theirs ? 10 : 5;
}

const clamp = (n: number) => Math.min(1, Math.max(0, n));
const ease = (n: number) => 1 - (1 - clamp(n)) ** 3;
const mix = (a: Holds, b: Holds, part: number): Holds => {
  const of = (k: keyof Holds) => a[k] + (b[k] - a[k]) * part;
  return { keys: Math.round(of("keys")), stored: of("stored"), connections: Math.round(of("connections")), photos: Math.round(of("photos")), documents: Math.round(of("documents")) };
};

function viewOf(p: Piece, s: Story, step: number, t: number, holds: Holds, now: number): ResourceView {
  const asleep = step === ASLEEP && t > 1.1;
  const base = { kind: p.kind, ref: p.ref, name: p.name, state: asleep ? ("idle" as const) : ("online" as const), ...facts };
  const says = asleep ? "Asleep" : "Running";
  const look: Look = { says, tone: asleep ? "quiet" : "good" };
  switch (p.kind) {
    case "service": {
      const online = step >= LIVE;
      const building = step === DEPLOY && t > ON_APP + SHOWS;
      const big = p.name === "live";
      return {
        ...base,
        sub: online ? (p.name === "web" ? s.address : s.address.replace("web-", `${p.name}-`)) : `acme/${s.project}`,
        state: building ? "starting" : online ? base.state : "idle",
        stateLabel: building ? "Building…" : online ? says : "Not deployed",
        note: online && asleep ? "$0.00/h" : undefined,
        stats: [["CPU", big ? "1 vCPU" : "0.5 vCPU"], ["memory", big ? "1 GB" : "512 MB"]],
        ...(online && { live: { at: now * 1000 - MINUTE * 1.2, revision: "a41c9e2" } }),
      };
    }
    case "postgres":
      return {
        ...base,
        sub: "Postgres 18 · 1 branch",
        stateLabel: says,
        stats: [["connections", String(holds.connections)], ["storage", formatBytes(holds.stored)]],
      };
    case "redis":
      return {
        ...base,
        sub: `${p.name}.redis.roll.sh:6379`,
        stateLabel: says,
        look,
        stats: [["memory", "1.3 MB"], ["keys", String(holds.keys)], ["limit", "256 MB"]],
        holds: { used: 1_400_000, of: 256 * 1024 ** 2 },
      };
    case "search":
      return { ...base, sub: `Elasticsearch · ${p.name}.search.roll.sh:443`, stateLabel: says, look, stats: [["indexes", "1"], ["documents", String(holds.documents)], ["stored", "1.1 MB"]] };
    default:
      return {
        ...base,
        state: "online",
        sub: "https://s3.roll.sh",
        stateLabel: "Public",
        look: { says: "Public", tone: "good" },
        stats: [["objects", String(holds.photos)], ["size", formatBytes((96_000_000 * holds.photos) / 48)]],
      };
  }
}

const positions = new Map<StoryId, Positions>();
function placesOf(id: StoryId, story: Story) {
  let all = positions.get(id);
  if (!all) positions.set(id, (all = Object.fromEntries(story.pieces.map((p) => [keyOf(p), drawnAt({ x: p.at[0], y: p.at[1] }, { w: 308, h: 140 })]))));
  return all;
}

const CHAT = { x: 1334, y: 560 };
/** When the pointer clicks on the app, to try it and to put it online. */
const ON_APP = 0.8;
const BOX = { x: 1290, y: 716 };
const SEND_BUTTON = { x: 1462, y: 713 };

/** `t`: seconds into the step, `theirs`: somebody picked it and waits for it. */
export function sceneAt(id: StoryId, step: number, t: number, theirs: boolean, now: number): Scene {
  const story = STORIES[id];
  const at = placesOf(id, story);
  const [app] = story.pieces;
  const appKey = keyOf(app);
  const inWindow = (p: Point): Point => ({ x: CANVAS.x + CANVAS.w / 2 + story.view.x + p.x * story.view.k, y: CANVAS.y + CANVAS.h / 2 - 26 + story.view.y + p.y * story.view.k });

  // ── the cards ──
  /** Not in this step (NaN), or long ago. */
  const clickAt = (i: number) => (i ? (step < CONNECT ? NaN : step > CONNECT ? -Infinity : restAt(i)) : step > WRITE ? -Infinity : APP_AT);
  const here = story.pieces.filter((_, i) => t >= clickAt(i) + SHOWS);
  const there = (p: Piece) => t >= clickAt(story.pieces.indexOf(p)) + SHOWS + JOINS;
  const lines = here.flatMap((p) => here.filter((o) => p.uses.includes(o.ref) && there(o) && there(p)).map((o) => [keyOf(p), keyOf(o)] as const));

  // ── what goes along them ──
  const sends: Send[] = [];
  const send = (id: string, line: string, from: number) => {
    const path = [app, story.pieces.find((p) => p.ref === line)!];
    // What an answer changes is one further on.
    for (const next of path[1].uses) path.push(story.pieces.find((p) => p.ref === next)!);
    path.slice(1).forEach((to, i) => {
      if (t >= from + i * SENT && t < from + (i + 1) * SENT) sends.push({ id: `${id}-${i}`, since: from + i * SENT, edge: `${keyOf(path[i])} ${keyOf(to)}` });
    });
    return from + (path.length - 1) * SENT;
  };
  /** One after the other, never two at once; when each of them was there. */
  const inTurn = (all: readonly string[], from: number) => all.map((line, i) => (from = send(`s${i}`, line, from) + GAP) - GAP);
  /** How much of what the step brings is in the cards. */
  let part = 1;
  // The bot that built it is the first to try it.
  if (step === TRY) part = Number(t >= inTurn(id === "shop" ? ["proj_main", "rdb_cache"] : COME[id].slice(0, 1), ON_APP + SHOWS).at(-1)!);
  // Each brings its share, counted up as it lands.
  if (step === LIVE) part = inTurn(COME[id], 0.9).reduce((sum, done) => sum + ease((t - done) / 0.9), 0) / COME[id].length;

  const [was, will] = step < TRY ? [NEW, NEW] : step === TRY ? [NEW, story.tried] : step === LIVE ? [story.tried, story.busy] : step === DEPLOY ? [story.tried, story.tried] : [story.busy, step === ASLEEP && t > 1.1 ? { ...story.busy, connections: 0 } : story.busy];
  const holds = mix(was, will, part);
  const cards = here.map((p, i) => {
    // The lamps are put in the search and their photos in the bucket as soon as those are there.
    const filled = step === CONNECT ? ease((t - clickAt(story.pieces.indexOf(p)) - SHOWS - JOINS) / 1.1) : 1;
    const view = viewOf(p, story, step, step === ASLEEP ? t - i * 0.16 : t, { ...holds, photos: Math.round(48 * filled), documents: Math.round(48 * filled) }, now);
    return saysOf({ type: "placed", key: keyOf(p), x: 0, y: 0, view }, null)!;
  });

  // ── the chat ──
  const letters = clamp((t - 0.35) / 1) * story.message.length;
  const sent = step > WRITE || t > 1.8;
  const answer = clamp((t - 0.3) / 1.5);
  const over = step > LIVE || (step === LIVE && answer >= 1);
  const chat = sent
    ? chatAt(story, step, now, {
        took: elapsed(step, Math.round(clamp(t / secondsOf(id, step, theirs)) * 16) / 16),
        said: step < LIVE ? null : over ? story.reply : story.reply.slice(0, wordEnd(story.reply, answer * story.reply.length)),
        over,
        begun: step > WRITE || t > 2.3,
      })
    : null;

  // ── the pointer ──
  const appAt = inWindow(at[appKey]);
  /** On the lower right of a card, clear of what it says. */
  const on = (key: string) => { const c = inWindow(at[key]); return { x: c.x + 112 * story.view.k, y: c.y + 48 * story.view.k }; };
  const clicksAt = step === WRITE ? [1.7, APP_AT] : step === CONNECT ? story.pieces.slice(1).map((_, i) => restAt(i + 1)) : step === TRY || step === DEPLOY ? [ON_APP] : [];
  const clicks = clicksAt.filter((c) => t >= c).length;
  /** The piece it's at, or on its way to. */
  const nextOne = 1 + clicksAt.filter((c) => t >= c + APART - REACH).length;
  const at_ = step === CONNECT ? keyOf(story.pieces[Math.min(nextOne, story.pieces.length - 1)]) : appKey;
  const pointer = step === WRITE && t < 1.2 ? BOX : step === WRITE && t < APP_AT - REACH ? SEND_BUTTON : step >= LIVE ? restOf(appAt) : on(at_);
  const clicked = clicks && (step === TRY || step === DEPLOY) ? appKey : null;

  // ── what a small window looks at ──
  const focus = step === WRITE && t < APP_AT - REACH ? CHAT : inWindow(at[at_]);

  return {
    id, step, story, cards, at, lines, sends, chat, dims: step === ASLEEP && t > 1.3, pointer, clicks, clicked, focus,
    typed: sent ? "" : story.message.slice(0, Math.round(letters)),
    busy: step < LIVE && sent,
  };
}

/** Out of the way, on nothing. */
const restOf = (app: Point): Point => ({ x: app.x + (app.x < CANVAS.x + CANVAS.w / 2 + 40 ? 260 : -300), y: Math.min(640, app.y + 330) });

/** Never in the middle of a word, or of a link's own signs. */
function wordEnd(text: string, n: number) {
  const link = /\]\([^)]*\)?/g;
  for (const m of text.matchAll(link)) if (n > text.lastIndexOf("[", m.index) && n < m.index + m[0].length) return text.lastIndexOf("[", m.index);
  const bold = text.indexOf("**", 2);
  if (n < bold + 2) return 0;
  const next = text.indexOf(" ", n);
  return next < 0 ? text.length : next;
}
