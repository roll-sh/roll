/**
 * A bot's generated face (docs/code/bots.md §10.1). A person's portrait is a field of dots; a bot's
 * is a face in its hexagon, in the bot's colour (`bot-color.ts`), its features in that colour's
 * ink. Two bots are told apart at 24 px without their colour, so the seed picks four things that
 * each change the picture's shape, not just its detail:
 *
 * - its **build**: a bare head, a screen its eyes sit on, a band across them, a cap or a jaw (a
 *   shade of the ink over part of the hexagon);
 * - its **eyes**: round, tall, wide, square, small, sleepy (lids), a visor bar or one big eye;
 * - what's at its **top**: an antenna, a notch, a seam, a bar, ears at its sides, or nothing;
 * - its **mouth**: a line, a smile, an o, a grill, dots, or none.
 *
 * Then how far apart and how high its eyes sit, its brows and cheeks. The seed draws them in the
 * same order at every size, so the eyes are the same eyes at 16 px and at 256. Everything is in a
 * box one unit wide; the hexagon's sides are at x 0.067 and 0.933.
 */

import { random } from "./portrait";

export type EyeKind = "round" | "tall" | "wide" | "square" | "dot" | "sleepy" | "visor" | "cyclops";
export type MouthKind = "none" | "line" | "smile" | "o" | "grill" | "dots";
export type TopKind = "none" | "antenna" | "notch" | "seam" | "bar" | "ears";
export type BuildKind = "bare" | "screen" | "band" | "cap" | "jaw";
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
  /** The mouth's (it moves while the bot writes), the top's (an antenna's tip) or a cheek's. */
  part: "mouth" | "top" | "cheek";
}

export interface BotFace {
  eyeKind: EyeKind;
  build: BuildKind;
  top: TopKind;
  mouthKind: MouthKind;
  /** One (a visor, one big eye) or two. */
  eyes: FaceRect[];
  /** Brows, or a sleepy face's lids. */
  brows: FaceRect[];
  /**
   * The build's shade: `shell` ones (a band, a cap, a jaw) are part of the head and clipped to the
   * hexagon; a `features` one (the screen) moves with the face.
   */
  plate: { rect: FaceRect; opacity: number; on: "shell" | "features" } | null;
  /** A mouth that's one shape: a line, an o. */
  mouth: FaceRect | null;
  /** A grill's bars, left to right (each moves while it talks). */
  bars: FaceRect[];
  /** A smile: a stroked curve, as a path in the unit box, and its stroke's width. */
  smile: { d: string; w: number; y: number } | null;
  /** The mouth's dots, an antenna's tip, the cheeks'. */
  dots: FaceDot[];
  /** What's at the top: an antenna's stem, a seam, a bar, ears. */
  marks: FaceRect[];
  notch: string | null;
  /** Seconds into the blink's cycle this face starts at, so a list of bots doesn't blink as one. */
  blink: number;
}

const EYES: Record<Exclude<EyeKind, "visor" | "cyclops">, [w: number, h: number, r: number]> = {
  round: [0.15, 0.15, 0.075],
  tall: [0.1, 0.2, 0.05],
  wide: [0.2, 0.1, 0.05],
  square: [0.145, 0.145, 0.03],
  dot: [0.095, 0.095, 0.0475],
  sleepy: [0.17, 0.085, 0.0425],
};
const EYE_KINDS: EyeKind[] = ["round", "tall", "wide", "square", "dot", "sleepy", "visor", "cyclops"];
const BUILDS: BuildKind[] = ["bare", "bare", "screen", "band", "cap", "jaw"];
const TOPS: TopKind[] = ["none", "antenna", "notch", "seam", "bar", "ears"];
const MOUTHS: MouthKind[] = ["line", "smile", "o", "grill", "dots", "none"];
const BROWS: BrowKind[] = ["none", "none", "flat", "tilt", "high"];

const pick = <T>(list: readonly T[], n: number): T => list[Math.min(list.length - 1, Math.floor(n * list.length))];

/** What tells a face from another at a glance: two seeds with the same key look alike at 24 px without colour. */
export function faceKey(seed: string): string {
  const f = botFace(seed, 64);
  return `${f.build}/${f.eyeKind}/${f.top}/${f.mouthKind}`;
}

/**
 * `seed`'s face for a picture `size` px wide. Under 28 px the eyes are a little larger and the marks
 * heavier; the mouth and the top from 20 px; brows from 36; cheeks from 40. The build shows at every
 * size: it's what still tells two heads apart at 16.
 */
export function botFace(seed: string, size: number, expression: Expression = "rest"): BotFace {
  const next = random(`face:${seed.toLowerCase()}`);
  const eyeKind = pick(EYE_KINDS, next());
  const build = pick(BUILDS, next());
  const top = pick(TOPS, next());
  const mouthKind = pick(MOUTHS, next());
  const gap = 0.26 + next() * 0.14;
  const eyeY = 0.44 + next() * 0.05;
  const browKind = pick(BROWS, next());
  const cheeks = next() < 0.3;
  const blink = next() * 5.6;
  const mouthY = 0.69 + next() * 0.03;
  const mouthW = 0.85 + next() * 0.3;

  const small = size < 28;
  // Heavier strokes as the picture shrinks, so a 1 px line is still there at 24.
  const heavy = size < 32 ? 1.5 : size < 56 ? 1.25 : 1;
  const grow = small ? 1.18 : 1;
  const single = eyeKind === "visor" || eyeKind === "cyclops";
  let [w, h, r] = eyeKind === "visor" ? [Math.max(0.5, gap + 0.22), 0.115, 0.0575] : eyeKind === "cyclops" ? [0.24, 0.24, 0.12] : EYES[eyeKind];
  w *= single ? (small ? 1.06 : 1) : grow;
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
  const half = single ? 0 : Math.max(gap, small ? 0.34 : 0) / 2;
  const eye = (cx: number): FaceRect => ({ x: cx - w / 2, y: eyeY - h / 2, w, h, r });
  const eyes = single ? [eye(0.5)] : [eye(0.5 - half), eye(0.5 + half)];
  const at = single ? [0.5] : [0.5 - half, 0.5 + half];

  const brows: FaceRect[] = [];
  if (eyeKind === "sleepy" && expression === "rest") {
    // The lids: flat, just over the eyes, at every size (they're what makes it sleepy).
    const lh = 0.034 * Math.min(heavy, 1.3);
    for (const cx of at) brows.push({ x: cx - (w * 1.12) / 2, y: eyeY - h / 2 - lh - 0.018, w: w * 1.12, h: lh, r: lh / 2 });
  } else if (size >= 36 && browKind !== "none" && expression === "rest") {
    const by = eyeY - h / 2 - (browKind === "high" ? 0.1 : 0.065);
    const bw = single ? Math.min(0.34, w * 0.9) : Math.min(0.16, Math.max(0.1, w * 0.95));
    at.forEach((cx, i) => brows.push({ x: cx - bw / 2, y: by - 0.016, w: bw, h: 0.032, r: 0.016, rot: browKind === "tilt" && !single ? (i === 0 ? -9 : 9) : 0 }));
  }

  let plate: BotFace["plate"] = null;
  if (build === "screen") {
    const pw = Math.min(0.72, (single ? w : 2 * half + w) + 0.2);
    plate = { rect: { x: 0.5 - pw / 2, y: eyeY - 0.15, w: pw, h: 0.3, r: 0.08 }, opacity: 0.2, on: "features" };
  } else if (build === "band") plate = { rect: { x: 0, y: eyeY - 0.11, w: 1, h: 0.22, r: 0 }, opacity: 0.2, on: "shell" };
  else if (build === "cap") plate = { rect: { x: 0, y: -0.1, w: 1, h: 0.4, r: 0 }, opacity: 0.3, on: "shell" };
  else if (build === "jaw") plate = { rect: { x: 0, y: 0.6, w: 1, h: 0.5, r: 0 }, opacity: 0.2, on: "shell" };

  const dots: FaceDot[] = [];
  const bars: FaceRect[] = [];
  let mouth: FaceRect | null = null;
  let smile: BotFace["smile"] = null;
  if (size >= 20) {
    const y = mouthY;
    const m = heavy;
    if (mouthKind === "line") {
      const mw = 0.2 * mouthW;
      mouth = { x: 0.5 - mw / 2, y: y - 0.02 * m, w: mw, h: 0.04 * m, r: 0.02 * m };
    } else if (mouthKind === "o") mouth = { x: 0.5 - 0.05 * m, y: y - 0.05 * m, w: 0.1 * m, h: 0.1 * m, r: 0.05 * m };
    else if (mouthKind === "smile") {
      const sw = 0.11 * mouthW;
      smile = { d: `M ${0.5 - sw} ${y - 0.03} Q 0.5 ${y + 0.07} ${0.5 + sw} ${y - 0.03}`, w: 0.036 * m, y: y + 0.01 };
    } else if (mouthKind === "grill") {
      const n = size < 32 ? 3 : 4;
      const bw = 0.04 * Math.min(m, 1.3);
      const step = size < 32 ? 0.085 : 0.066;
      for (let i = 0; i < n; i++) bars.push({ x: 0.5 + (i - (n - 1) / 2) * step - bw / 2, y: y - 0.055, w: bw, h: 0.11, r: bw / 2 });
    } else if (mouthKind === "dots") for (const dx of [-0.085, 0, 0.085]) dots.push({ x: 0.5 + dx, y, r: 0.024 * m, opacity: 1, part: "mouth" });
  }

  const marks: FaceRect[] = [];
  let notch: string | null = null;
  if (size >= 20) {
    const t = Math.min(heavy, 1.3);
    if (top === "antenna") {
      marks.push({ x: 0.5 - 0.018 * t, y: 0.13, w: 0.036 * t, h: 0.13, r: 0.018 * t });
      dots.push({ x: 0.5, y: 0.125, r: 0.05 * t, opacity: 1, part: "top" });
    } else if (top === "notch") notch = "M 0.43 0.07 L 0.57 0.07 L 0.5 0.19 Z";
    else if (top === "seam") marks.push({ x: 0.5 - 0.02 * t, y: 0.06, w: 0.04 * t, h: 0.17, r: 0.02 * t });
    else if (top === "bar") marks.push({ x: 0.37, y: 0.22, w: 0.26, h: 0.045 * t, r: 0.0225 * t });
    else if (top === "ears") for (const x of [0.085, 0.915 - 0.06 * t]) marks.push({ x, y: eyeY - 0.09, w: 0.06 * t, h: 0.18, r: 0.03 * t });
  }
  if (size >= 40 && cheeks) for (const dx of [-0.28, 0.28]) dots.push({ x: 0.5 + dx, y: mouthY - 0.07, r: 0.04, opacity: 0.18, part: "cheek" });

  return { eyeKind, build, top, mouthKind, eyes, brows, plate, mouth, bars, smile, dots, marks, notch, blink };
}
