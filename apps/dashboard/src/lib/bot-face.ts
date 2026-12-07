/**
 * A bot's generated face (docs/code/bots.md §10.1). A person's portrait is a field of dots; a bot's
 * is a face in its hexagon, in the bot's colour (`bot-color.ts`), its features in that colour's
 * ink. The seed picks, always in the same order so a bot is the same everywhere: its eyes (round,
 * tall, wide, square, small, slits, a visor or one big eye) and how far apart and how high they
 * sit, a mark at the top (a notch, a seam, bolts at its sides, a bar, a dot or a row of them), its
 * brows, its mouth (a dash, a short or wide one, dots, levels, a smile, a small o) and cheeks. Two
 * eyes (or a visor) read as a face at 16 px; the top mark and the eyes tell two bots apart at 28
 * without their colour. Everything is in a box one unit wide.
 */

import { random } from "./portrait";

export type EyeKind = "round" | "tall" | "wide" | "square" | "dot" | "slit" | "visor" | "cyclops";
export type MouthKind = "none" | "dash" | "short" | "wide" | "dots" | "levels" | "smile" | "o";
export type TopKind = "none" | "notch" | "seam" | "bolts" | "bar" | "dot" | "dots" | "band";
export type BrowKind = "none" | "flat" | "tilt" | "high";
/** What a face is doing; `rest` is the seed's own eyes. */
export type Expression = "rest" | "low" | "shut";

export interface FaceRect {
  x: number;
  y: number;
  w: number;
  h: number;
  /** Corner radius. */
  r: number;
  /** Degrees about its centre (a brow's slant). */
  rot?: number;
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
  eyeKind: EyeKind;
  /** One (a visor, one big eye) or two. */
  eyes: FaceRect[];
  brows: FaceRect[];
  /** A mouth that's one shape: a dash, an o. */
  mouth: FaceRect | null;
  /** A smile: a stroked curve, as a path in the unit box, and its stroke's width. */
  smile: { d: string; w: number; y: number } | null;
  /** The mouth's dots, the forehead's, the cheeks'. */
  dots: FaceDot[];
  /** What's at the top: a notch (a path), a seam, bolts, a bar, a band of squares. */
  marks: FaceRect[];
  notch: string | null;
  /** Seconds into the blink's cycle this face starts at, so a list of bots doesn't blink as one. */
  blink: number;
}

const EYES: Record<Exclude<EyeKind, "visor" | "cyclops">, [w: number, h: number, r: number]> = {
  round: [0.15, 0.15, 0.075],
  tall: [0.105, 0.2, 0.0525],
  wide: [0.19, 0.105, 0.0525],
  square: [0.14, 0.14, 0.036],
  dot: [0.105, 0.105, 0.0525],
  slit: [0.19, 0.06, 0.03],
};
const EYE_KINDS: EyeKind[] = ["round", "tall", "wide", "square", "dot", "slit", "visor", "cyclops", "round", "tall"];
const MOUTHS: MouthKind[] = ["dash", "short", "wide", "dots", "levels", "smile", "o", "none", "smile", "dots"];
const TOPS: TopKind[] = ["none", "notch", "seam", "bolts", "bar", "dot", "dots", "band", "notch", "seam"];
const BROWS: BrowKind[] = ["none", "none", "flat", "tilt", "high"];

const pick = <T>(list: readonly T[], n: number): T => list[Math.min(list.length - 1, Math.floor(n * list.length))];

/**
 * `seed`'s face for a picture `size` px wide. The small sizes keep only what reads: under 28 px the
 * eyes (a little larger) and a strong top mark; the mouth from 28; brows from 36; the quiet top
 * marks (dots, a band) and cheeks from 40. Every size draws from the seed in the same order, so
 * the eyes are the same eyes at 16 px and at 256.
 */
export function botFace(seed: string, size: number, expression: Expression = "rest"): BotFace {
  const next = random(`face:${seed.toLowerCase()}`);
  const eyeKind = pick(EYE_KINDS, next());
  const gap = 0.24 + next() * 0.16;
  const eyeY = 0.43 + next() * 0.07;
  const mouthKind = pick(MOUTHS, next());
  const top = pick(TOPS, next());
  const browKind = pick(BROWS, next());
  const cheeks = next() < 0.3;
  const levels = Array.from({ length: 5 }, () => next());
  const blink = next() * 5.6;
  const mouthY = 0.67 + next() * 0.04;

  const small = size < 28;
  const grow = small ? 1.22 : 1;
  const single = eyeKind === "visor" || eyeKind === "cyclops";
  let [w, h, r] = eyeKind === "visor" ? [Math.max(0.5, gap + 0.2), 0.12, 0.06] : eyeKind === "cyclops" ? [0.23, 0.23, 0.115] : EYES[eyeKind];
  w *= single ? (small ? 1.08 : 1) : grow;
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
  const half = single ? 0 : Math.max(gap, small ? 0.33 : 0) / 2;
  const eye = (cx: number): FaceRect => ({ x: cx - w / 2, y: eyeY - h / 2, w, h, r });
  const eyes = single ? [eye(0.5)] : [eye(0.5 - half), eye(0.5 + half)];

  const brows: FaceRect[] = [];
  if (size >= 36 && browKind !== "none" && expression === "rest") {
    const by = eyeY - h / 2 - (browKind === "high" ? 0.1 : 0.065);
    const bw = single ? Math.min(0.34, w * 0.9) : Math.min(0.16, Math.max(0.1, w * 0.95));
    const at = single ? [0.5] : [0.5 - half, 0.5 + half];
    at.forEach((cx, i) => brows.push({ x: cx - bw / 2, y: by - 0.016, w: bw, h: 0.032, r: 0.016, rot: browKind === "tilt" && !single ? (i === 0 ? -9 : 9) : 0 }));
  }

  const dots: FaceDot[] = [];
  let mouth: FaceRect | null = null;
  let smile: BotFace["smile"] = null;
  if (!small) {
    const y = mouthY;
    // Under 56 px the mouth is drawn heavier, so it's still a mouth at 36.
    const m = size < 56 ? 1.3 : 1;
    if (mouthKind === "dash") mouth = { x: 0.5 - 0.085, y: y - 0.02 * m, w: 0.17, h: 0.04 * m, r: 0.02 * m };
    else if (mouthKind === "short") mouth = { x: 0.5 - 0.05, y: y - 0.02 * m, w: 0.1, h: 0.04 * m, r: 0.02 * m };
    else if (mouthKind === "wide") mouth = { x: 0.5 - 0.14, y: y - 0.015 * m, w: 0.28, h: 0.03 * m, r: 0.015 * m };
    else if (mouthKind === "o") mouth = { x: 0.5 - 0.045 * m, y: y - 0.045 * m, w: 0.09 * m, h: 0.09 * m, r: 0.045 * m };
    else if (mouthKind === "smile") smile = { d: `M ${0.5 - 0.1} ${y - 0.025} Q 0.5 ${y + 0.065} ${0.5 + 0.1} ${y - 0.025}`, w: 0.038 * m, y: y + 0.01 };
    else if (mouthKind === "dots") for (const dx of [-0.082, 0, 0.082]) dots.push({ x: 0.5 + dx, y, r: 0.024 * m, opacity: 1, part: "mouth" });
    else if (mouthKind === "levels") levels.forEach((l, i) => dots.push({ x: 0.5 + (i - 2) * 0.066, y, r: (0.015 + l * 0.018) * m, opacity: 0.6 + l * 0.4, part: "mouth" }));
  }

  const marks: FaceRect[] = [];
  let notch: string | null = null;
  // The strong marks read at sidebar size; the quiet ones only from 40.
  if (size >= 20) {
    if (top === "notch") notch = "M 0.44 0.085 L 0.56 0.085 L 0.5 0.18 Z";
    else if (top === "seam") marks.push({ x: 0.48, y: 0.07, w: 0.04, h: 0.15, r: 0.02 });
    else if (top === "bolts") for (const x of [0.115, 0.845]) marks.push({ x, y: eyeY - 0.06, w: 0.04, h: 0.12, r: 0.02 });
    else if (top === "bar") marks.push({ x: 0.39, y: 0.215, w: 0.22, h: 0.04, r: 0.02 });
  }
  if (size >= 40) {
    if (top === "dot") dots.push({ x: 0.5, y: 0.225, r: 0.03, opacity: 0.7, part: "brow" });
    else if (top === "dots") for (const dx of [-0.07, 0, 0.07]) dots.push({ x: 0.5 + dx, y: 0.235, r: 0.018, opacity: 0.55, part: "brow" });
    else if (top === "band") for (const dx of [-0.105, -0.035, 0.035, 0.105]) marks.push({ x: 0.5 + dx - 0.022, y: 0.2, w: 0.044, h: 0.044, r: 0.01 });
  }
  if (size >= 40 && cheeks) for (const dx of [-0.29, 0.29]) dots.push({ x: 0.5 + dx, y: mouthY - 0.06, r: 0.04, opacity: 0.18, part: "cheek" });

  return { eyeKind, eyes, brows, mouth, smile, dots, marks, notch, blink };
}
