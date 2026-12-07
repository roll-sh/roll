/**
 * A bot's generated face (docs/code/bots.md §10.1). A person's portrait is a field of dots; a bot's
 * is a face: two eyes and, from 28 px up, a small mouth, inside its hexagon. Two eyes read as a
 * face at 16 px, so "that's a bot" never rests on the outline alone. The seed picks the head
 * (lit, or dark with lit features), the eyes' shape and spacing, the mouth and what's above the
 * eyes, so each bot is its own and the same everywhere. Everything is in a box one unit wide.
 */

import { random } from "./portrait";

export type EyeKind = "round" | "tall" | "wide" | "square";
export type MouthKind = "none" | "dots" | "dash" | "levels";
/** What a face is doing; `rest` is the seed's own eyes. */
export type Expression = "rest" | "low" | "shut";

export interface FaceRect {
  x: number;
  y: number;
  w: number;
  h: number;
  /** Corner radius. */
  r: number;
}

export interface FaceDot {
  x: number;
  y: number;
  r: number;
  opacity: number;
  /** The mouth's (it moves while the bot writes), the forehead's or a cheek's. */
  part: "mouth" | "brow" | "cheek";
}

export interface BotFace {
  /** A lit head with dark features; otherwise a dark head with lit ones. */
  lit: boolean;
  eyes: [FaceRect, FaceRect];
  mouth: FaceRect | null;
  /** The mouth's dots, the forehead's, the cheeks'. */
  dots: FaceDot[];
  /** Seconds into the blink's cycle this face starts at, so a list of bots doesn't blink as one. */
  blink: number;
}

const EYES: Record<EyeKind, [w: number, h: number, r: number]> = {
  round: [0.15, 0.15, 0.075],
  tall: [0.105, 0.2, 0.0525],
  wide: [0.19, 0.105, 0.0525],
  square: [0.14, 0.14, 0.036],
};
const EYE_KINDS: EyeKind[] = ["round", "tall", "wide", "square", "round", "tall"];
const MOUTHS: MouthKind[] = ["dots", "dash", "levels", "none", "dots", "levels"];

const pick = <T>(list: readonly T[], n: number): T => list[Math.min(list.length - 1, Math.floor(n * list.length))];

/**
 * `seed`'s face for a picture `size` px wide. The small sizes keep only what reads: under 28 px
 * the eyes alone, a little larger; the forehead from 48 px; the cheeks from 56 px. Every size
 * draws from the seed in the same order, so the eyes are the same eyes at 16 px and at 256.
 */
export function botFace(seed: string, size: number, expression: Expression = "rest"): BotFace {
  const next = random(`face:${seed.toLowerCase()}`);
  const lit = next() < 0.4;
  const kind = pick(EYE_KINDS, next());
  const gap = 0.29 + next() * 0.07;
  const eyeY = 0.445 + next() * 0.04;
  const mouthKind = pick(MOUTHS, next());
  const top = next();
  const cheeks = next() < 0.3;
  const levels = Array.from({ length: 5 }, () => next());
  const blink = next() * 5.6;

  const small = size < 28;
  const grow = small ? 1.22 : 1;
  let [w, h, r] = EYES[kind];
  w *= grow;
  h *= grow;
  r *= grow;
  if (expression === "low") {
    h = Math.max(0.05, h * 0.42);
    r = Math.min(r, h / 2);
  } else if (expression === "shut") {
    w = Math.max(w, 0.15) * 1.04;
    h = small ? 0.06 : 0.04;
    r = h / 2;
  }
  const half = Math.max(gap, small ? 0.33 : 0) / 2;
  const eye = (cx: number): FaceRect => ({ x: cx - w / 2, y: eyeY - h / 2, w, h, r });

  const dots: FaceDot[] = [];
  let mouth: FaceRect | null = null;
  if (!small) {
    const y = 0.69;
    // Under 56 px the mouth is drawn heavier, so it's still a mouth at 36.
    const m = size < 56 ? 1.3 : 1;
    if (mouthKind === "dash") mouth = { x: 0.5 - 0.085, y: y - 0.02 * m, w: 0.17, h: 0.04 * m, r: 0.02 * m };
    else if (mouthKind === "dots") for (const dx of [-0.082, 0, 0.082]) dots.push({ x: 0.5 + dx, y, r: 0.024 * m, opacity: 1, part: "mouth" });
    else if (mouthKind === "levels") levels.forEach((l, i) => dots.push({ x: 0.5 + (i - 2) * 0.066, y, r: (0.015 + l * 0.018) * m, opacity: 0.6 + l * 0.4, part: "mouth" }));
  }
  if (size >= 48) {
    if (top < 0.3) dots.push({ x: 0.5, y: 0.235, r: 0.027, opacity: 0.6, part: "brow" });
    else if (top < 0.55) for (const dx of [-0.07, 0, 0.07]) dots.push({ x: 0.5 + dx, y: 0.245, r: 0.016, opacity: 0.45, part: "brow" });
  }
  if (size >= 56 && cheeks) for (const dx of [-0.31, 0.31]) dots.push({ x: 0.5 + dx, y: 0.6, r: 0.02, opacity: 0.4, part: "cheek" });

  return { lit, eyes: [eye(0.5 - half), eye(0.5 + half)], mouth, dots, blink };
}
