/**
 * A bot's seeded face (docs/code/bots.md §10.1). The outline and the large areas of ink carry
 * its identity down to 16px. Smaller details drop away, but the seed always makes the same
 * choices in the same order. Outlines and plate paths use a 100 × 100 box, moving features a
 * unit box.
 */
import { REGULAR, type HexProfile } from "./bot-hex";
import { SHAPES, SHAPE_KINDS, type EyeKind, type MouthKind, type Shape, type ShapeKind } from "./bot-shapes";
import { random } from "./portrait";

export type { EyeKind, MouthKind };
export type TopKind = "none" | "antenna" | "notch" | "seam" | "bar" | "ears";
export type Expression = "rest" | "low" | "shut";

export interface FaceRect {
  x: number;
  y: number;
  w: number;
  h: number;
  r: number;
}

const CLASSICS = ["bare", "soft", "headset", "goggles", "screen", "hood", "band", "wings", "cap", "split", "jaw", "lens"] as const;
export const BUILDS = [...SHAPE_KINDS, ...CLASSICS] as const;
export type BuildKind = (typeof BUILDS)[number];

interface Design extends Partial<Shape> {
  profile: HexProfile;
  /** A mask turns with the face. A plate drawn on the shell stays clipped to its outline. */
  mask?: string;
  /** Features that lie over the ink of the shell. Inset masks always surround the eyes. */
  cutout?: "eyes" | "left" | "mouth" | "mark";
  /** Room to look around inside a lens or on one side of a split face. */
  gaze?: number;
}

const DESIGNS: Record<BuildKind, Design> = {
  ...SHAPES,
  bare: { profile: REGULAR },
  soft: { profile: [47, 7, 21, 76, 93, 19] },
  headset: {
    profile: [45, 1, 21, 81, 99, 14],
    shell: "M0 34H10Q16 34 16 40V55Q16 61 10 61H0Z M100 34H90Q84 34 84 40V55Q84 61 90 61H100Z",
    eyeGap: 0.28,
    eyeScale: 0.85,
    gaze: 0.7,
  },
  goggles: {
    profile: [47, 4, 29, 72, 96, 17],
    mask: "M16 45a17.5 17.5 0 1 0 35 0a17.5 17.5 0 1 0-35 0 M49 45a17.5 17.5 0 1 0 35 0a17.5 17.5 0 1 0-35 0",
    eyeY: 0.45,
    eyeGap: 0.33,
    eyeScale: 0.85,
    mouthY: 0.73,
    gaze: 0.6,
  },
  lens: {
    profile: [38, 0, 23, 76, 100, 14],
    mask: "M25 42a25 25 0 1 0 50 0a25 25 0 1 0-50 0",
    eyeY: 0.42,
    mouthY: 0.77,
  },
  screen: {
    profile: [47, 7, 18, 79, 93, 14],
    mask: "M28 24H72Q87 24 87 39V51Q87 66 72 66H28Q13 66 13 51V39Q13 24 28 24Z",
    eyeY: 0.45,
    mouthY: 0.75,
    gaze: 0.8,
  },
  hood: {
    profile: [42, 0, 30, 82, 98, 17],
    mask: "M17 53Q17 45 26 40L43 30Q50 26 57 30L74 40Q83 45 83 53V67Q83 76 74 76H26Q17 76 17 67Z",
    eyeY: 0.55,
    eyeGap: 0.28,
    eyeScale: 0.85,
    gaze: 0.75,
  },
  band: {
    profile: [44, 4, 29, 71, 96, 6],
    shell: "M0 28H100V64H0Z",
    cutout: "eyes",
    eyeY: 0.46,
    eyeScale: 0.85,
    mouthY: 0.75,
    gaze: 0.6,
  },
  wings: {
    profile: [47, 5, 17, 66, 96, 11],
    shell: "M0 22L42 28Q50 29 58 28L100 22V54L64 63Q50 65 36 63L0 54Z",
    cutout: "eyes",
    eyeY: 0.45,
    eyeGap: 0.3,
    eyeScale: 0.85,
    mouthY: 0.75,
    gaze: 0.5,
  },
  cap: {
    profile: [43, 0, 24, 80, 96, 14],
    shell: "M0 0H100V35L56 27Q50 26 44 27L0 35Z",
    cutout: "mark",
    eyeY: 0.51,
    mouthY: 0.76,
    gaze: 0.75,
  },
  split: {
    profile: [39, 0, 17, 72, 100, 12],
    shell: "M0 0H50V100H0Z",
    cutout: "left",
    eyeY: 0.49,
    eyeGap: 0.34,
    eyeScale: 0.85,
    gaze: 0.4,
  },
  jaw: {
    profile: [45, 3, 22, 73, 98, 10],
    shell: "M0 52L29 61Q35 63 40 63H60Q65 63 71 61L100 52V100H0Z",
    cutout: "mouth",
    eyeY: 0.43,
    eyeScale: 0.92,
    gaze: 0.55,
    mouthY: 0.75,
  },
};

interface Traits {
  build: BuildKind;
  eyeKind: EyeKind;
  top: TopKind;
  mouthKind: MouthKind;
}

export interface BotFace extends Traits {
  design: Design;
  eyes: (FaceRect & { lid?: FaceRect; angle?: number })[];
  mouth: FaceRect | null;
  bars: FaceRect[];
  smile: { d: string; w: number; y: number } | null;
  dots: { x: number; y: number; r: number }[];
  mark?: string;
}

/** Fixed to the shell, so a turn of the head never carries a mark over its edge. */
const MARKS: Record<Exclude<TopKind, "none">, string> = {
  antenna: "M48 18a5 5 0 1 1 4 0v5a2 2 0 0 1-4 0Z",
  notch: "M39 0H61L50 20Z",
  seam: "M47.5 0h5v19a2.5 2.5 0 0 1-5 0Z",
  bar: "M40 16h20a2.5 2.5 0 0 1 0 5H40a2.5 2.5 0 0 1 0-5Z",
  ears: "M11 41a3 3 0 0 1 6 0v12a3 3 0 0 1-6 0Z M83 41a3 3 0 0 1 6 0v12a3 3 0 0 1-6 0Z",
};

const EYES: Record<EyeKind, [w: number, h: number, r: number, angle?: number]> = {
  round: [0.15, 0.15, 0.075],
  tall: [0.105, 0.2, 0.055],
  wide: [0.19, 0.105, 0.055],
  square: [0.145, 0.145, 0.035],
  dot: [0.11, 0.11, 0.055],
  sleepy: [0.16, 0.09, 0.045],
  visor: [0.48, 0.11, 0.055],
  cyclops: [0.23, 0.23, 0.115],
  slant: [0.11, 0.21, 0.055, 16],
  diamond: [0.132, 0.132, 0.022, 45],
  slash: [0.32, 0.11, 0.055, -38],
  arc: [0.19, 0.125, 0],
};
const PAIRS: EyeKind[] = ["round", "tall", "wide", "square", "dot", "sleepy"];
const SINGLES: EyeKind[] = ["visor", "cyclops"];
const EYE_KINDS = [...PAIRS, ...SINGLES];
const TOPS: TopKind[] = ["none", "antenna", "notch", "seam", "bar", "ears"];
const MOUTHS: MouthKind[] = ["line", "smile", "o", "grill", "dots", "none"];

const pick = <T>(list: readonly T[], n: number): T => list[Math.floor(n * list.length)];

export const isShape = (name: BuildKind): name is ShapeKind => Object.hasOwn(SHAPES, name);
const isBuild = (name: string): name is BuildKind => Object.hasOwn(DESIGNS, name);

/** A saved silhouette carries its name so adding a new one won't move a person's choice.
 * The owner/handle default can draw any build. Earlier picks keep the original twelve. */
function traits(seed: string, next: () => number): Traits {
  const eyes = next();
  const head = next();
  const mark = next();
  const mouth = next();
  const named = /^bot:shape_([a-z]+)_[a-z0-9]+$/i.exec(seed)?.[1].toLowerCase();
  const chosen = named && isBuild(named) ? named : undefined;
  let build = chosen ?? pick(seed.includes("/") ? BUILDS : CLASSICS, head);
  if (isShape(build)) {
    const shape: Shape = SHAPES[build];
    return { build, eyeKind: pick(shape.eyes, eyes), top: "none", mouthKind: shape.mouths ? pick(shape.mouths, mouth) : "none" };
  }
  // A named build determines which eyes fit. For older seeds the eyes chose the build.
  let eyeKind = pick(EYE_KINDS, eyes);
  if (chosen === "lens") eyeKind = pick(SINGLES, eyes);
  if (chosen === "goggles" || chosen === "split") eyeKind = pick(PAIRS, eyes);
  if (!chosen) {
    const single = SINGLES.includes(eyeKind);
    if (single && (build === "goggles" || build === "split")) build = "lens";
    if (build === "lens" && !single) build = "goggles";
  }
  let top = pick(TOPS, mark);
  let mouthKind = pick(MOUTHS, mouth);
  // Leave the large shapes room. A split face has just the two contrasting eyes.
  if (build === "split" || build === "screen" || build === "lens" || build === "hood") top = "none";
  if (top === "ears" && build !== "bare" && build !== "soft") top = "none";
  if (build === "split" || build === "hood") mouthKind = "none";
  return { build, eyeKind, top, mouthKind };
}

const faceRandom = (seed: string) => random(`face:${seed.toLowerCase()}`);

export const faceTraits = (seed: string) => traits(seed, faceRandom(seed));

/** Identity at 24px, independent of colour, motion and the size of the picture. */
export function faceKey(face: string | Traits): string {
  const { build, eyeKind, top, mouthKind } = typeof face === "string" ? faceTraits(face) : face;
  return `${build}/${eyeKind}/${top}/${mouthKind}`;
}

/**
 * One seed per build. Mix two silhouettes for each classic, preferring builds the picker
 * hasn't shown yet, then ones the team hasn't taken. The profile supplies its own first face.
 */
export function faceSeeds(taken: readonly string[], selected?: string, recent: readonly string[] = []): string[] {
  const team = taken.map(faceTraits);
  const shown = recent.map(faceTraits);
  const seen = new Set([...team, ...shown].map(faceKey));
  const visited = new Set(shown.map((f) => f.build));
  const familiar = new Set(team.map((f) => f.build));
  const current = selected ? faceTraits(selected) : null;
  const eyes = new Set(current ? [current.eyeKind] : []);
  const remaining = BUILDS.filter((b) => b !== current?.build);
  const prefer = (list: BuildKind[], test: (b: BuildKind) => boolean) => {
    const matches = list.filter(test);
    return matches.length ? matches : list;
  };
  const out: string[] = [];
  let suffix = Math.floor(Math.random() * 36 ** 8);
  while (remaining.length) {
    const unseen = prefer(remaining, (b) => !visited.has(b));
    const fresh = prefer(unseen, (b) => !familiar.has(b));
    const mixed = prefer(fresh, (b) => isShape(b) === (out.length % 3 !== 2));
    const build = mixed[Math.floor(Math.random() * mixed.length)];
    remaining.splice(remaining.indexOf(build), 1);

    // Vary the expression without changing the silhouette. Even if every expression is
    // taken, that build must still be available in the full picker.
    const sample = () => {
      const seed = `shape_${build}_${(suffix++).toString(36)}`;
      return { seed, face: faceTraits(`bot:${seed}`) };
    };
    let choice = sample();
    for (let i = 0; i < 24; i++) {
      if (!seen.has(faceKey(choice.face)) && !eyes.has(choice.face.eyeKind)) break;
      const next = sample();
      if (!seen.has(faceKey(next.face))) choice = next;
    }
    eyes.add(choice.face.eyeKind);
    out.push(choice.seed);
  }
  return out;
}

/** Give narrow masks room for the eyes to look around even on a small, moving head. */
export function botFace(seed: string, size: number): BotFace {
  const next = faceRandom(seed);
  const identity = traits(seed, next);
  const { build, eyeKind, top, mouthKind } = identity;
  const gap = 0.27 + next() * 0.1;
  const design = DESIGNS[build];
  const { eyeY = 0.47, mouthY = eyeKind === "cyclops" ? 0.73 : 0.7 } = design;
  const mouthW = 0.85 + next() * 0.3;
  const small = size < 28;
  const heavy = size < 32 ? 1.4 : size < 56 ? 1.2 : 1;
  const single = eyeKind === "visor" || eyeKind === "cyclops" || eyeKind === "slash";
  const scale = top === "ears" ? 0.85 : design.eyeScale ?? 1;
  // Only pairs need enlarging at small sizes. A single eye needs the gap to the mouth
  // when looking down, and a full-width visor needs room to turn inside the screen.
  const grow = (small && !single ? 1.13 : 1) * scale;
  const [width, height, radius, rotation] = EYES[eyeKind];
  const visor = eyeKind === "visor";
  const w = (visor && build === "lens" ? 0.29 : visor && design.body ? 0.4 : width) * grow;
  const h = height * grow;
  const r = radius * grow;
  const half = (top === "ears" ? 0.28 : design.eyeGap ?? Math.max(gap, small ? 0.32 : 0)) / 2;
  const at = single ? [0.5] : [0.5 - half, 0.5 + half];
  const lidH = eyeKind === "sleepy" ? 0.034 * Math.min(heavy, 1.3) : 0;
  const lidSpace = lidH ? lidH + 0.024 : 0;
  const angle = build === "lens" && eyeKind === "visor" ? -36 : build === "wings" && eyeKind === "tall" ? 16 : rotation;
  const eyes = at.map((cx) => {
    const x = cx - w / 2;
    // Centre the eye and its lid together, including on the narrowest bands.
    const y = eyeY + (lidSpace - h) / 2;
    const lid = lidH ? { x, y: y - lidSpace, w, h: lidH, r: lidH / 2 } : undefined;
    return { x, y, w, h, r, lid, angle };
  });

  const dots: BotFace["dots"] = [];
  const bars: FaceRect[] = [];
  let mouth: FaceRect | null = null;
  let smile: BotFace["smile"] = null;
  if (size >= 20) {
    const y = mouthY;
    const m = heavy;
    if (mouthKind === "line") {
      const mw = 0.2 * mouthW;
      mouth = { x: 0.5 - mw / 2, y: y - 0.02 * m, w: mw, h: 0.04 * m, r: 0.02 * m };
    } else if (mouthKind === "o") mouth = { x: 0.5 - 0.04 * m, y: y - 0.04 * m, w: 0.08 * m, h: 0.08 * m, r: 0.04 * m };
    else if (mouthKind === "smile") {
      const sw = 0.11 * mouthW;
      smile = { d: `M ${0.5 - sw} ${y - 0.03} Q 0.5 ${y + 0.07} ${0.5 + sw} ${y - 0.03}`, w: 0.036 * m, y: y + 0.01 };
    } else if (mouthKind === "grill") {
      const n = size < 32 ? 3 : 4;
      const bw = 0.04 * Math.min(m, 1.3);
      const step = size < 32 ? 0.085 : 0.066;
      for (let i = 0; i < n; i++) bars.push({ x: 0.5 + (i - (n - 1) / 2) * step - bw / 2, y: y - 0.045, w: bw, h: 0.09, r: bw / 2 });
    } else if (mouthKind === "dots") for (const dx of [-0.085, 0, 0.085]) dots.push({ x: 0.5 + dx, y, r: 0.024 * m });
  }

  const mark = size >= 20 && top !== "none" ? MARKS[top] : undefined;
  return { ...identity, design, eyes, mouth, bars, smile, dots, mark };
}
