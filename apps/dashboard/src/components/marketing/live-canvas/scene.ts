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

/** Somebody who came: under the app's card, in the line before it, in it, or on their way out. */
export type Visitor = { id: string; who: number; place: number | "in" | "gone" };
/** What a visitor has the app fetch or keep, on its way along a line. `since`: when it set off, in seconds of the step. */
export type Send = { id: string; edge: string; who: number; since: number; what: "order" | "cart" | "search" | "photo" | "name" | "answer" };
export type Scene = {
  id: StoryId;
  step: number;
  story: Story;
  cards: Says[];
  at: Positions;
  /** By the card it comes from and the one it goes to. */
  lines: Edge[];
  /** The cards on their way down since then, by whose box they hang from, and the ropes on their way back up. */
  letting: { key: string; by: number; since: number }[];
  ropes: { key: string; by: number; since: number }[];
  visitors: Visitor[];
  sends: Send[];
  /** In the message box, not sent yet. */
  typed: string;
  chat: Chat | null;
  busy: boolean;
  /** Nobody is there: it dims. */
  dims: boolean;
  /** Who's busy enough with it to lean over. */
  leans: number | null;
  /** Where the pointer is, in the window, and how often it has pressed in this step. */
  pointer: Point;
  presses: number;
  /** What a window too narrow for all of it looks at. */
  focus: Point;
  /** The website is open over it. */
  opened: boolean;
};

const MINUTE = 60_000;
const facts = { meta: "", facts: [] };
export const keyOf = (p: Pick<Piece, "kind" | "ref">) => `${p.kind}:${p.ref}`;

/** How long one takes to come down, and how long after it's there its line is drawn. */
export const DOWN = 1.05;
/** And its rope back up. */
export const UP = 0.5;
const APART = 0.72;
/** When each of a step's pieces sets off. */
const APP_AT = 2;
const restAt = (i: number) => 0.25 + (i - 1) * APART;

/** Who comes once it's online, and what each of them has it do: which of the app's lines, and what goes along it. */
const COME: Record<StoryId, readonly (readonly [line: string, what: Send["what"]])[]> = {
  shop: [["sc_catalog", "search"], ["rdb_cache", "cart"], ["proj_main", "order"], ["photos", "photo"], ["proj_main", "order"], ["rdb_cache", "cart"]],
  list: [["rdb_cache", "name"], ["rdb_cache", "name"], ["rdb_cache", "name"], ["rdb_cache", "name"], ["rdb_cache", "name"], ["rdb_cache", "name"]],
  quiz: [["svc_api", "answer"], ["svc_api", "answer"], ["svc_api", "answer"], ["svc_api", "answer"], ["svc_api", "answer"], ["svc_api", "answer"]],
};
const EVERY = 0.85;
/** From setting off to the front of the line, to being in, and what they send to being there. */
const WALK = 0.75;
const GO_IN = 0.35;
export const SENT = 0.85;
/** After the last one is in, the website opens; whoever picked it doesn't wait for all of them. */
const opensAt = (theirs: boolean) => (theirs ? 3.6 : 6.4);
const LAST = 5;

/** How long a step takes, live. */
export function secondsOf(id: StoryId, step: number, theirs: boolean) {
  const n = STORIES[id].pieces.length;
  if (step === WRITE) return 4.4;
  if (step === CONNECT) return restAt(n - 1) + DOWN + 1.1;
  if (step === TRY) return id === "quiz" ? 4 : 3.2;
  if (step === DEPLOY) return 2.4;
  if (step === LIVE) return opensAt(theirs) + 4.6;
  return 4.8;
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
      const building = step === DEPLOY && t > 0.35;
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
/** Beside what it says it does, on nothing. */
const BESIDE = { x: 1440, y: 612 };
const BOX = { x: 1290, y: 716 };
const SEND_BUTTON = { x: 1462, y: 713 };

/** `t`: seconds into the step, `theirs`: somebody picked it and waits for it. */
export function sceneAt(id: StoryId, step: number, t: number, theirs: boolean, now: number): Scene {
  const story = STORIES[id];
  const at = placesOf(id, story);
  const [app, ...rest] = story.pieces;
  const appKey = keyOf(app);
  const inWindow = (p: Point): Point => ({ x: CANVAS.x + CANVAS.w / 2 + story.view.x + p.x * story.view.k, y: CANVAS.y + CANVAS.h / 2 - 26 + story.view.y + p.y * story.view.k });

  // ── the cards ──
  /** Not in this step (NaN), or long ago. */
  const setsOff = (i: number) => (i ? (step < CONNECT ? NaN : step > CONNECT ? -Infinity : restAt(i)) : step > WRITE ? -Infinity : APP_AT);
  const here = story.pieces.filter((_, i) => t >= setsOff(i));
  const ropes = story.pieces.flatMap((p, i) => (t >= setsOff(i) && t < setsOff(i) + DOWN + UP ? [{ key: keyOf(p), by: p.by, since: setsOff(i) }] : []));
  const letting = ropes.filter((r) => t < r.since + DOWN);
  const there = (p: Piece) => t >= setsOff(story.pieces.indexOf(p)) + DOWN;
  const lines = here.flatMap((p) => here.filter((o) => p.uses.includes(o.ref) && there(o) && there(p)).map((o) => [keyOf(p), keyOf(o)] as const));

  // ── who comes ──
  const visitors: Visitor[] = [];
  const sends: Send[] = [];
  /** How much of what the step brings is in the cards. */
  let part = 1;
  const send = (id: string, line: string, what: Send["what"], who: number, from: number) => {
    const path = [app, story.pieces.find((p) => p.ref === line)!];
    // What an answer changes is one further on.
    for (const next of path[1].uses) path.push(story.pieces.find((p) => p.ref === next)!);
    path.slice(1).forEach((to, i) => {
      if (t >= from + i * SENT && t < from + (i + 1) * SENT) sends.push({ id: `${id}-${i}`, since: from + i * SENT, edge: `${keyOf(path[i])} ${keyOf(to)}`, who, what });
    });
    return from + (path.length - 1) * SENT;
  };
  if (step === TRY) {
    // The bot that built it is the first to try it.
    const [line, what] = id === "shop" ? (["proj_main", "order"] as const) : COME[id][0];
    if (t > 0.3 && t < 3.1) visitors.push({ id: "own", who: -1, place: t < 0.3 + WALK ? 0 : t < 2.2 ? "in" : "gone" });
    let done = send("own", line, what, -1, 0.3 + WALK + GO_IN);
    if (id === "shop") done = Math.max(done, send("own2", "rdb_cache", "cart", -1, 0.3 + WALK + GO_IN + 0.2));
    part = t >= done ? 1 : 0;
  }
  if (step === LIVE) {
    const arrived = COME[id].map(([line, what], i) => {
      const from = 0.35 + i * EVERY;
      if (t >= from) {
        const goesIn = from + WALK;
        // The ones before it still wait: it stands behind them.
        const ahead = COME[id].filter((_, j) => j < i && t < 0.35 + j * EVERY + WALK).length;
        if (i === LAST || t < goesIn + 2.6) visitors.push({ id: `v${i}`, who: i, place: t < goesIn ? ahead : t > goesIn + 1.4 && i < LAST ? "gone" : "in" });
      }
      return send(`v${i}`, line, what, i, from + WALK + GO_IN);
    });
    // Each brings its share, counted up as it lands.
    part = arrived.reduce((sum, done) => sum + ease((t - done) / 0.7), 0) / arrived.length;
  }
  // The last one stays a while, then leaves, and it all goes to sleep.
  if (step === ASLEEP && t < 1.6) visitors.push({ id: `v${LAST}`, who: LAST, place: t < 0.25 ? "in" : "gone" });

  const [was, will] = step < TRY ? [NEW, NEW] : step === TRY ? [NEW, story.tried] : step === LIVE ? [story.tried, story.busy] : step === DEPLOY ? [story.tried, story.tried] : [story.busy, step === ASLEEP && t > 1.1 ? { ...story.busy, connections: 0 } : story.busy];
  const holds = mix(was, will, part);
  const cards = here.map((p, i) => {
    // The lamps are put in the search and their photos in the bucket as soon as those are there.
    const filled = step === CONNECT ? ease((t - setsOff(story.pieces.indexOf(p)) - DOWN - 0.1) / 1.1) : 1;
    const view = viewOf(p, story, step, step === ASLEEP ? t - i * 0.16 : t, { ...holds, photos: Math.round(48 * filled), documents: Math.round(48 * filled) }, now);
    return saysOf({ type: "placed", key: keyOf(p), x: 0, y: 0, view }, null)!;
  });

  // ── the chat ──
  const letters = clamp((t - 0.35) / 1) * story.message.length;
  const sent = step > WRITE || t > 1.6;
  const answer = clamp((t - 0.3) / 1.5);
  const over = step > LIVE || (step === LIVE && answer >= 1);
  const chat = sent
    ? chatAt(story, step, now, {
        took: elapsed(step, Math.round(clamp(t / secondsOf(id, step, theirs)) * 16) / 16),
        said: step < LIVE ? null : over ? story.reply : story.reply.slice(0, wordEnd(story.reply, answer * story.reply.length)),
        over,
        begun: step > WRITE || t > 2,
      })
    : null;

  // ── the pointer ──
  const appAt = inWindow(at[appKey]);
  const opens = step === LIVE && t >= opensAt(theirs);
  let pointer: Point = BESIDE;
  let presses = 0;
  if (step === WRITE && t < 1.15) pointer = BOX;
  else if (step === WRITE && t < 2.1) (pointer = SEND_BUTTON), (presses = Number(t > 1.55));
  else if (step === LIVE && t > opensAt(theirs) - 1.1) (pointer = { x: appAt.x + 40, y: appAt.y + 10 }), (presses = Number(t >= opensAt(theirs) - 0.1));
  else if (step === LIVE || step === ASLEEP) pointer = { x: appAt.x + (appAt.x < CANVAS.x + CANVAS.w / 2 + 40 ? 260 : -300), y: Math.min(640, appAt.y + 330) };

  // ── what a small window looks at ──
  const lately = letting.at(-1) ?? (step === CONNECT ? { key: keyOf(rest.at(-1)!) } : null);
  const focus = step === WRITE && t < 2 ? CHAT : lately ? inWindow(at[lately.key]) : appAt;

  return {
    id, step, story, cards, at, lines, letting, ropes, visitors, sends, chat, dims: step === ASLEEP && t > 1.3, pointer, presses, focus,
    typed: sent ? "" : story.message.slice(0, Math.round(letters)),
    busy: step < LIVE && sent,
    leans: letting.at(-1)?.by ?? (step < LIVE && step !== WRITE ? story.seat : null),
    opened: opens,
  };
}

/** Never in the middle of a word, or of a link's own signs. */
function wordEnd(text: string, n: number) {
  const link = /\]\([^)]*\)?/g;
  for (const m of text.matchAll(link)) if (n > text.lastIndexOf("[", m.index) && n < m.index + m[0].length) return text.lastIndexOf("[", m.index);
  const bold = text.indexOf("**", 2);
  if (n < bold + 2) return 0;
  const next = text.indexOf(" ", n);
  return next < 0 ? text.length : next;
}
