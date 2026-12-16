/**
 * A bot's head as a body (docs/code/bots.md §10.1): what it does in each state, as poses over time,
 * and how a pose becomes the avatar's transforms. Pure (no DOM, no clock): `bot-head.ts` runs it
 * on the page's one ticker, and the server and reduced motion draw `restPose`, so the first paint
 * and a still head say the state the same way.
 *
 * The head has depth. Turning it moves the hexagon a little and narrows it, moves the features
 * further than the outline, and the eyes further still; so it reads as a head turning, not a
 * sticker sliding. Everything is small: someone at the next desk, not a mascot.
 */

import type { DisplayState } from "./bots-api";
import type { Activity } from "./bot-activity";
import type { BotFace } from "./bot-face";
import { random } from "./portrait";

/** What the head acts out: a display state, refined by the activity while it works. */
export type Behaviour =
  | "idle"
  | "done"
  | "thinking"
  | "busy"
  | Activity
  | "asking"
  | "blocked"
  | "failed"
  | "stopped"
  | "asleep"
  | "waiting";

export function behaviourOf({ state, activity, asleep, waiting }: { state?: DisplayState; activity?: Activity | null; asleep?: boolean; waiting?: boolean }): Behaviour {
  if (waiting) return "waiting";
  if (asleep) return "asleep";
  switch (state) {
    case "working":
      return activity ?? "busy";
    case "thinking":
      // Thinking covers writing text (bots.md §2.3): a caller that knows it's writing says so.
      return activity === "writing" ? "writing" : "thinking";
    case "needs_you":
      return "asking";
    case "blocked":
      return "blocked";
    case "failed":
      return "failed";
    case "done":
      return "done";
    case "stopped":
      return "stopped";
    default:
      return "idle";
  }
}

const BUSY: ReadonlySet<Behaviour> = new Set(["thinking", "busy", "reading", "searching", "editing", "running", "writing"]);
export const isBusy = (b: Behaviour) => BUSY.has(b);

/**
 * A bot's own way of moving, from its seed: its tempo and where it is in its loops (so a list of
 * bots never moves as one), which side it tilts to, and how much it tilts, nods and sways.
 */
export interface Temperament {
  /** Loop speed, 0.86–1.14. */
  tempo: number;
  /** Seconds into every loop it starts at. */
  phase: number;
  side: 1 | -1;
  tilt: number;
  nod: number;
  sway: number;
  /** Mean seconds between blinks, and between idle glances. */
  blinkEvery: number;
  glanceEvery: number;
}

export function temperament(seed: string): Temperament {
  const next = random(`motion:${seed.toLowerCase()}`);
  return {
    tempo: 0.86 + next() * 0.28,
    phase: next() * 12,
    side: next() < 0.5 ? -1 : 1,
    tilt: 0.75 + next() * 0.55,
    nod: 0.75 + next() * 0.55,
    sway: 0.7 + next() * 0.6,
    blinkEvery: 3.6 + next() * 2.8,
    glanceEvery: 8 + next() * 7,
  };
}

/**
 * One moment of the head. Offsets are shares of the picture's size; angles in degrees.
 * `turn` (−1 left … 1 right) and `pitch` (−1 up … 1 down) are where the head faces; `eyeX`/`eyeY`
 * where the eyes look within it. `open` is the lids (1 open, 0 shut); `mouth` how much it's
 * talking and `talk` the talking's phase.
 */
export interface Pose {
  tilt: number;
  x: number;
  y: number;
  lean: number;
  turn: number;
  pitch: number;
  eyeX: number;
  eyeY: number;
  open: number;
  mouth: number;
  talk: number;
}

export const NEUTRAL: Readonly<Pose> = Object.freeze({ tilt: 0, x: 0, y: 0, lean: 0, turn: 0, pitch: 0, eyeX: 0, eyeY: 0, open: 1, mouth: 0, talk: 0 });
export const CHANNELS = ["tilt", "x", "y", "lean", "turn", "pitch", "eyeX", "eyeY", "open", "mouth"] as const;

const TAU = Math.PI * 2;
const clamp = (v: number, lo: number, hi: number) => (v < lo ? lo : v > hi ? hi : v);
const smooth = (v: number) => {
  const t = clamp(v, 0, 1);
  return t * t * (3 - 2 * t);
};
const wave = (t: number, period: number, at = 0) => Math.sin(TAU * (t / period + at));
const frac = (v: number) => v - Math.floor(v);
/** 1 inside [a, b] of a cycle, easing in and out over `edge`. */
const within = (u: number, a: number, b: number, edge: number) => smooth((u - a) / edge) * (1 - smooth((u - b + edge) / edge));

/** The still pose that says a behaviour: the server's first paint, reduced motion, and where each loop is centred. */
export function restPose(b: Behaviour, tm: Temperament): Pose {
  const side = tm.side;
  switch (b) {
    case "thinking":
      return { ...NEUTRAL, tilt: side * 5 * tm.tilt, y: -0.004, turn: side * 0.2, pitch: -0.3, eyeX: side * 0.6, eyeY: -0.75 };
    case "reading":
      return { ...NEUTRAL, tilt: side * 1, turn: 0, pitch: 0.3, eyeX: -0.2, eyeY: 0.05 };
    case "searching":
      return { ...NEUTRAL, tilt: side * 1.5, turn: side * 0.35, pitch: -0.05, eyeX: side * 0.75 };
    case "editing":
      return { ...NEUTRAL, tilt: side * 1.5, y: 0.008, pitch: 0.5, eyeY: 0.65 };
    case "running":
      return { ...NEUTRAL, y: 0.006, lean: 0.035, pitch: 0.15, eyeY: 0.12 };
    case "writing":
      return { ...NEUTRAL, y: -0.005, pitch: -0.2, eyeY: -0.15, mouth: 0.5, talk: 1.2 };
    case "busy":
      return { ...NEUTRAL, tilt: side * 3, pitch: 0.22, eyeX: side * 0.45, eyeY: 0.2 };
    case "asking":
      return { ...NEUTRAL, tilt: side * 7 * tm.tilt, pitch: -0.12, eyeY: -0.1 };
    case "blocked":
      return { ...NEUTRAL, tilt: -side * 2, y: 0.012, pitch: 0.35, eyeY: 0.3, open: 0.42 };
    case "failed":
      return { ...NEUTRAL, tilt: -side * 1.5, y: 0.014, pitch: 0.4, eyeY: 0.25, open: 0 };
    case "asleep":
      return { ...NEUTRAL, tilt: side * 3, y: 0.014, pitch: 0.35, eyeY: 0.2, open: 0 };
    default:
      // A copy: the loops add to what this returns.
      return { ...NEUTRAL };
  }
}

/** What a picture this size keeps (docs/code/bots.md §10.1, "Sizes"). */
export const keeps = (size: number) => ({
  /** Below 20 px only the eyes move: the head, the outline and the features stay put. */
  head: size >= 20,
  blink: size >= 20,
  glance: size >= 24,
  /** The slow loops of a still state (breathing, asleep, on hold). */
  breathe: size >= 40,
  /** The slightest breathing at rest. */
  idleBreathe: size >= 64,
});

/** Whether a behaviour moves on its own at this size (it needs frames while it holds). */
export function loops(b: Behaviour, size: number): boolean {
  if (isBusy(b)) return true;
  const k = keeps(size);
  if (b === "blocked" || b === "asleep") return k.breathe;
  if (b === "idle" || b === "done") return k.idleBreathe;
  return false;
}

/**
 * Where the head is in a behaviour's loop at `t` loop-seconds (real time × tempo, plus the bot's
 * phase). Busy loops are 1–2.4 s; a still state's breathing is slower.
 */
export function loopPose(b: Behaviour, t: number, tm: Temperament, size: number): Pose {
  const p = restPose(b, tm);
  const side = tm.side;
  const k = keeps(size);
  switch (b) {
    case "thinking": {
      // The eyes lead a curious tilt. Look up to one side, then consider the other.
      const u = frac(t / 2.4);
      const look = side * (1 - 2 * within(u, 0.31, 0.93, 0.16));
      const lift = (1 + wave(t, 1.2, 0.08)) / 2;
      p.eyeX = look * 0.82;
      p.eyeY = -0.8 * lift;
      p.turn = 0.46 * look;
      p.pitch = -0.42 * lift;
      p.tilt = 7 * tm.tilt * look;
      p.x = 0.009 * look;
      p.y = 0.009 - 0.025 * lift;
      p.open = 0.72 + 0.28 * lift;
      return p;
    }
    case "reading": {
      // Along a line (most of the beat), back to the start of the next one (quickly), four lines a page.
      const line = 1.7;
      const u = frac(t / line);
      const row = Math.floor(t / line) % 4;
      const along = u < 0.8 ? -0.65 + 1.3 * (0.25 * (u / 0.8) + 0.75 * smooth(u / 0.8)) : 0.65 - 1.3 * smooth((u - 0.8) / 0.2);
      p.eyeX = along;
      p.eyeY = -0.25 + row * 0.18;
      p.turn = along * 0.75;
      p.pitch += row * 0.06;
      p.x = along * 0.014;
      p.y = 0.014 * within(u, 0.72, 1, 0.13);
      p.tilt = along * 5;
      p.open = 0.8;
      return p;
    }
    case "searching": {
      // Left, a look, right, a look, back.
      const u = frac(t / 2.4);
      const look = within(u, 0.42, 0.98, 0.14) - within(u, 0, 0.56, 0.14);
      const dir = side * look;
      p.eyeX = dir * 0.85;
      p.turn = dir * 0.6;
      p.tilt = dir * 5;
      p.x = dir * 0.012;
      p.y = -0.012 * Math.abs(look);
      p.open = 1 - 0.4 * within(frac(t / 1.2), 0.42, 0.8, 0.12);
      return p;
    }
    case "editing": {
      // Small steady nods over the keys; the eyes drift along the line it's typing.
      const tap = wave(t, 0.62);
      const line = wave(t, 1.86);
      p.y = 0.016 * tm.nod * tap;
      p.pitch = 0.28 + 0.28 * tap;
      p.eyeY = 0.42 + 0.25 * tap;
      p.eyeX = 0.7 * line;
      p.turn = 0.35 * line;
      p.tilt = line * 4;
      p.open = 0.84 - 0.14 * tap;
      return p;
    }
    case "running": {
      // Lean in to watch the command, then look back up for the result.
      const watch = wave(t, 1.8);
      p.y = 0.013 * tm.nod * watch;
      p.pitch = 0.35 * watch;
      p.lean = 0.014 - 0.01 * watch;
      p.eyeY = 0.55 * watch;
      p.eyeX = side * 0.55 * wave(t, 1.8, 0.2);
      p.turn = side * 0.28 * wave(t, 1.8, 0.15);
      p.tilt = side * 4 * watch;
      p.open = 0.84 - 0.16 * watch;
      return p;
    }
    case "writing": {
      // Head up, talking quietly: the mouth's beat is uneven, like speech; a small nod with the phrase.
      const say = 0.55 + 0.25 * wave(t, 0.53) + 0.2 * wave(t, 0.31, 0.3);
      const pause = 1 - within(frac(t / 3.3), 0.78, 0.98, 0.06);
      p.mouth = clamp(say, 0, 1) * pause;
      p.talk = (TAU * t) / 0.42;
      // A face without a mouth still speaks with its head and eyes.
      const phrase = side * wave(t, 2.1);
      const nod = wave(t, 1.05) * pause;
      p.y = 0.014 * tm.nod * nod;
      p.pitch = 0.3 * nod;
      p.eyeY = 0.28 * nod;
      p.eyeX = 0.4 * phrase;
      p.turn = 0.28 * phrase;
      p.tilt = 5 * phrase;
      p.open = 0.84 + 0.16 * nod;
      return p;
    }
    case "busy": {
      // The plain busy pose: the eyes go side to side, the head a little with them.
      const at = side * wave(t, 2);
      p.eyeX = 0.82 * at;
      p.turn = 0.5 * at;
      p.x = 0.012 * at;
      p.y = 0.012 * wave(t, 1, 0.25);
      p.pitch = 0.24 * wave(t, 1);
      p.tilt = 5 * tm.sway * at;
      return p;
    }
    case "blocked":
    case "asleep": {
      if (!k.breathe) return p;
      p.y += 0.005 * wave(t, 3.6);
      p.lean += 0.006 * wave(t, 3.6, 0.2);
      return p;
    }
    case "idle":
    case "done": {
      if (!k.idleBreathe) return p;
      p.y += 0.002 * wave(t, 4);
      p.lean += 0.003 * wave(t, 4, 0.2);
      return p;
    }
    default:
      return p;
  }
}

/**
 * How long until the loop's current gesture ends, so leaving it finishes the gesture rather than
 * cutting it (a nod, a line, a look): at most `cap` seconds, else 0 and the springs carry it.
 */
export function beatLeft(b: Behaviour, t: number, cap = 0.45): number {
  const beat: Partial<Record<Behaviour, number>> = { thinking: 1.2, reading: 1.7, searching: 0.6, editing: 0.62, running: 0.9, writing: 0.42, busy: 1 };
  const n = beat[b];
  if (!n) return 0;
  const left = n - (t % n);
  return left <= cap ? left : 0;
}

/** A one-off movement on entering a state, seen only when the state changes while it's shown. */
export type Gesture = "nod" | "ask" | "shake";

export function gestureOf(from: Behaviour | null, to: Behaviour): Gesture | null {
  if (!from || from === to) return null;
  if (to === "failed") return "shake";
  if (to === "asking") return "ask";
  if ((to === "done" || to === "idle") && isBusy(from)) return "nod";
  return null;
}

export const GESTURE_SECONDS: Record<Gesture, number> = { nod: 0.7, ask: 0.9, shake: 0.6 };

/** A gesture's offsets `s` seconds after it starts. */
export function gesturePose(g: Gesture, s: number, tm: Temperament): Partial<Pose> {
  const u = clamp(s / GESTURE_SECONDS[g], 0, 1);
  const bump = Math.sin(Math.PI * u) ** 2;
  switch (g) {
    case "nod":
      return { y: 0.02 * tm.nod * bump, pitch: 0.35 * bump };
    case "ask": {
      // It comes round first, then one small nod as it starts asking.
      const v = clamp((s - 0.25) / 0.55, 0, 1);
      const nod = Math.sin(Math.PI * v) ** 2;
      return { y: 0.016 * tm.nod * nod, pitch: 0.25 * nod };
    }
    case "shake": {
      // One small shake (AGENTS.md: "error: red plus a small jolt"), eyes still open while it shakes.
      const fade = 1 - smooth(u);
      const sh = Math.sin(TAU * 2 * u) * fade;
      return { turn: 0.7 * sh, x: 0.016 * sh, tilt: 2 * sh, open: 1 - smooth((u - 0.6) / 0.4) };
    }
  }
}

/** A blink's closing, 0–1, `s` seconds into it: down quickly, up a little slower. */
export function blinkAt(s: number): number {
  if (s < 0 || s > 0.24) return 0;
  return s < 0.08 ? smooth(s / 0.08) : s < 0.11 ? 1 : 1 - smooth((s - 0.11) / 0.13);
}
export const BLINK_SECONDS = 0.24;

/** Which behaviours blink, glance, and turn toward the pointer. */
export const blinks = (b: Behaviour) => b !== "failed" && b !== "asleep" && b !== "stopped" && b !== "waiting" && b !== "blocked";
export const glances = (b: Behaviour) => b === "idle" || b === "done";
/** `near`: the head turns toward a pointer that comes close; `page`: it faces the pointer wherever it is. */
export function attends(b: Behaviour, look: boolean): "none" | "near" | "page" {
  if (b === "asking") return "page";
  if (b === "idle" || b === "done") return look ? "page" : "near";
  return "none";
}

/** Where the pointer is from the head: a direction (each −1…1) and how much it pulls (0–1). */
export interface Pull {
  x: number;
  y: number;
  w: number;
}

/** The pull of a pointer `dx`, `dy` px from the centre of a picture `size` px wide. */
export function pullOf(dx: number, dy: number, size: number, mode: "near" | "page"): Pull {
  const far = Math.hypot(dx, dy);
  const reach = mode === "page" ? Infinity : Math.max(size * 3.5, 110);
  const w = mode === "page" ? 1 : 1 - smooth((far - reach * 0.45) / (reach * 0.55));
  // Full turn from a picture's width (or 160 px) away; nearer, in proportion.
  const k = Math.min(1, far / Math.max(size, 160)) / (far || 1);
  return { x: clamp(dx * k, -1, 1), y: clamp(dy * k, -1, 1), w };
}

/** A pose turned toward the pointer: asking faces it (head and eyes), idle turns a little. */
export function attend(p: Pose, pull: Pull, b: Behaviour): Pose {
  if (!pull.w) return p;
  const face = b === "asking" ? 1 : 0.55;
  return {
    ...p,
    turn: p.turn + pull.x * 0.4 * face * pull.w,
    pitch: p.pitch + pull.y * 0.3 * face * pull.w,
    eyeX: p.eyeX + (pull.x * 0.75 - p.eyeX) * pull.w,
    eyeY: p.eyeY + (pull.y * 0.6 - p.eyeY) * pull.w,
  };
}

// ── from a pose to the picture ──

/** The face's parts in pixels, as the transforms need them. */
export interface Rig {
  size: number;
  eyes: { cx: number; cy: number }[];
  /** Keep a turn centred on the face even when the head has ears or a tall crest. */
  pivotY: number;
  faceScale: number;
  /** Share of the gaze travel that fits in this face. */
  gaze: number;
  /** An eye's height scale when shut, and its width scale (shut eyes are a little wider). */
  shutY: number;
  shutX: number;
  mouth: { kind: "dash" | "open" | "dots" | "levels"; at: { cx: number; cy: number }[] } | null;
}

export function rigOf(face: BotFace | null, size: number): Rig {
  if (!face) return { size, eyes: [], pivotY: 0.56, faceScale: 1, gaze: 1, shutY: 1, shutX: 1, mouth: null };
  const e = face.eyes[0];
  const { body, eyeScale = 1, profile } = face.design;
  const faceScale = body ? Math.min(profile[0] / 48, (profile[4] - profile[1]) / 75) : 1;
  const shutH = (size < 28 ? 0.06 : 0.04) * eyeScale;
  // A diagonal eye closes into the same thin line as an upright one.
  const angle = Math.abs(e.angle ?? 0) * (Math.PI / 180);
  const diameter = Math.min(e.w, e.h, 2 * e.r);
  const eyeHeight = (e.w - diameter) * Math.sin(angle) + (e.h - diameter) * Math.cos(angle) + diameter;
  const mouthDots = face.dots;
  return {
    size,
    pivotY: body ? (profile[1] + profile[4]) / 200 : 0.56,
    faceScale,
    gaze: body ? faceScale * 0.5 : face.top === "ears" ? 0.7 : face.design.gaze ?? 1,
    eyes: face.eyes.map((r) => ({ cx: (r.x + r.w / 2) * size, cy: (r.y + r.h / 2) * size })),
    shutY: Math.min(0.4, shutH / eyeHeight),
    shutX: e.angle || face.eyeKind === "arc" ? 1 : (Math.max(e.w, 0.15 * eyeScale) * 1.04) / e.w,
    mouth: face.mouth
      ? { kind: face.mouthKind === "line" ? "dash" : "open", at: [{ cx: (face.mouth.x + face.mouth.w / 2) * size, cy: (face.mouth.y + face.mouth.h / 2) * size }] }
      : face.smile
        ? { kind: "open", at: [{ cx: 0.5 * size, cy: face.smile.y * size }] }
        : mouthDots.length
          ? { kind: "dots", at: mouthDots.map((d) => ({ cx: d.x * size, cy: d.y * size })) }
          : face.bars.length
            ? { kind: "levels", at: face.bars.map((b) => ({ cx: (b.x + b.w / 2) * size, cy: (b.y + b.h / 2) * size })) }
            : null,
  };
}

/** Every transform the picture carries, as SVG `transform` attributes ("" for none). */
export interface Frame {
  head: string;
  shell: string;
  features: string;
  eyes: string;
  eye: string[];
  mouth: string[];
}

const n = (v: number) => {
  const r = Math.round(v * 100) / 100;
  return r === 0 ? "0" : String(r);
};
const about = (cx: number, cy: number, sx: number, sy: number) =>
  Math.abs(sx - 1) < 0.002 && Math.abs(sy - 1) < 0.002 ? "" : `translate(${n(cx)} ${n(cy)}) scale(${sx.toFixed(3)} ${sy.toFixed(3)}) translate(${n(-cx)} ${n(-cy)})`;
const move = (x: number, y: number) => (Math.abs(x) < 0.005 && Math.abs(y) < 0.005 ? "" : `translate(${n(x)} ${n(y)})`);
const join = (...parts: string[]) => parts.filter(Boolean).join(" ");

/**
 * A pose as transforms. The head turns about its neck (low in the hexagon); the outline moves a
 * little and narrows as it turns; the features move further (the parallax that makes it a head);
 * the eyes further still. Small pictures move their features and eyes a little more, so the
 * motion still reads at 24 px; below 20 px only the eyes move.
 */
export function frameOf(p: Pose, rig: Rig): Frame {
  const s = rig.size;
  const c = s / 2;
  const neck = s * 0.82;
  // Small heads move their eyes and features further (and nod further), so a busy bot is
  // unmistakably busy at sidebar size; from 64 px the shares are as they are.
  const amp = s < 32 ? 1.8 : s < 64 ? 1.15 : 1;
  const famp = (s < 32 ? 1.55 : s < 64 ? 1.12 : 1) * rig.faceScale;
  const hamp = s < 32 ? 2 : s < 64 ? 1.3 : 1;
  const k = keeps(s);
  const open = clamp(p.open, 0, 1);
  const sy = Math.max(rig.shutY, open);
  const sx = 1 + (rig.shutX - 1) * (1 - open);
  const travel = s * rig.gaze;
  const eyes = k.head
    ? move((p.eyeX * 0.048 * amp + p.turn * 0.016) * travel, (p.eyeY * 0.035 * amp + p.pitch * 0.012) * travel)
    : move((p.eyeX * 0.05 + p.turn * 0.04) * travel, (p.eyeY * 0.04 + p.pitch * 0.03) * travel);
  const mouth: string[] = [];
  if (rig.mouth) {
    const { at, kind } = rig.mouth;
    const m = clamp(p.mouth, 0, 1);
    at.forEach((d, i) => {
      if (m < 0.01) return mouth.push("");
      if (kind === "dash" || kind === "open") {
        const o = 0.5 + 0.5 * Math.sin(p.talk);
        const stretch = kind === "dash" ? 2 : 0.65;
        return mouth.push(about(d.cx, d.cy, 1 - 0.32 * m * o, 1 + stretch * m * o));
      }
      if (kind === "dots") return mouth.push(move(0, -m * 0.02 * s * Math.max(0, Math.sin(p.talk + i * 1.25))));
      const g = 1 + 0.55 * m * (0.5 + 0.5 * Math.sin(p.talk + i * 1.7));
      // A grill's bars, each a little taller in turn.
      return mouth.push(about(d.cx, d.cy, 1, g));
    });
  }
  // The ring's gap stops growing at 3px. At 96px even a full nod (2.6%) fits inside it.
  // Cap the outline's travel there and let the face take the rest of the tilt.
  const shellSize = Math.min(s, 96);
  const shellMotion = shellSize / s;
  const shellTilt = clamp(p.tilt * 0.4, -2.5, 2.5) * shellMotion;
  const faceTilt = p.tilt - shellTilt;
  const lean = clamp(p.lean, -0.025, 0.025) * shellMotion;
  return {
    head: k.head
      ? join(
          move(p.x * hamp * shellSize, p.y * hamp * shellSize),
          Math.abs(shellTilt) < 0.02 ? "" : `rotate(${shellTilt.toFixed(2)} ${n(c)} ${n(c)})`,
          about(c, neck, 1 + lean, 1 + lean),
        )
      : "",
    shell: k.head ? join(move(p.turn * 0.014 * shellSize, p.pitch * 0.01 * shellSize), about(c, c, 1 - Math.abs(p.turn) * 0.035, 1 - Math.abs(p.pitch) * 0.025)) : "",
    features: k.head
      ? join(move(p.turn * 0.05 * famp * s, p.pitch * 0.04 * famp * s), Math.abs(faceTilt) < 0.02 ? "" : `rotate(${faceTilt.toFixed(2)} ${n(c)} ${n(s * rig.pivotY)})`)
      : "",
    eyes,
    eye: rig.eyes.map((e) => about(e.cx, e.cy, sx, sy)),
    mouth,
  };
}
