/** A bot's seeded silhouette and two eyes (docs/code/bots.md §10.1). */
import type { HexProfile } from "./bot-hex";
import { SHAPES, SHAPE_KINDS, type EyeKind, type MouthKind, type Shape, type ShapeKind } from "./bot-shapes";
import { random } from "./portrait";

export type { EyeKind, MouthKind };
export type TopKind = "none" | "antenna" | "notch" | "seam" | "bar" | "ears";
export type Expression = "rest" | "low" | "shut";

const CLASSICS = ["bare", "soft", "headset", "goggles", "screen", "hood", "band", "wings", "cap", "split", "jaw", "lens"] as const;
export const BUILDS = [...SHAPE_KINDS, ...CLASSICS] as const;
export type BuildKind = (typeof BUILDS)[number];

interface Design extends Partial<Shape> {
  profile: HexProfile;
}

const DESIGNS: Record<BuildKind, Design> = {
  ...SHAPES,
  bare: { profile: [43, 2, 22, 76, 96, 17] },
  soft: { profile: [46, 10, 20, 78, 89, 28] },
  headset: {
    profile: [35, 11, 23, 78, 91, 23],
    body: "M1 43Q1 35 9 35H20V66H9Q1 66 1 58ZM99 43Q99 35 91 35H80V66H91Q99 66 99 58Z",
  },
  goggles: {
    profile: [34, 33, 39, 61, 67, 12],
    body: "M50 28C34 8 3 19 3 50C3 81 34 92 50 72C66 92 97 81 97 50C97 19 66 8 50 28Z",
    eyeGap: 0.41,
  },
  screen: {
    profile: [43, 20, 26, 85, 91, 18],
    body: "M47 24V15a7 7 0 1 1 6 0V24Z",
    eyeY: 0.55,
  },
  hood: { profile: [39, -1, 34, 92, 94, 15], eyeY: 0.555 },
  band: { profile: [47, 21, 21, 79, 79, 29], eyeGap: 0.34 },
  wings: {
    profile: [29, 26, 34, 58, 83, 12],
    body: "M50 24Q70 23 89 15Q100 10 97 25C90 60 68 86 50 86S10 60 3 25Q0 10 11 15Q30 23 50 24Z",
    eyeY: 0.48,
  },
  cap: {
    profile: [34, 14, 40, 76, 80, 14],
    body: "M6 60C6 -5 94 -5 94 60V70Q94 85 79 85H21Q6 85 6 70Z",
    eyeY: 0.55,
  },
  split: {
    profile: [29, 24, 34, 62, 86, 15],
    body: "M50 21C24 -5 1 17 5 44Q8 65 40 89Q50 97 60 89Q92 65 95 44C99 17 76 -5 50 21Z",
    eyeGap: 0.32,
    eyeY: 0.45,
  },
  jaw: { profile: [44, 9, 14, 58, 99, 14], eyeY: 0.415, eyeGap: 0.34 },
  lens: {
    profile: [34, 12, 27, 73, 88, 17],
    body: "M50 7a43 43 0 1 1 0 86a43 43 0 1 1 0 -86Z",
    eyeGap: 0.265,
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
  eyes: { x: number; y: number; w: number; h: number }[];
}

// The original eye names are part of saved faces. Every pair now uses rounded strokes.
const EYES: Record<EyeKind, [width: number, height: number]> = {
  round: [0.12, 0.19],
  tall: [0.108, 0.24],
  wide: [0.14, 0.18],
  square: [0.13, 0.21],
  dot: [0.115, 0.15],
  sleepy: [0.125, 0.16],
  visor: [0.105, 0.21],
  cyclops: [0.14, 0.22],
  slant: [0.11, 0.22],
  diamond: [0.12, 0.21],
  slash: [0.11, 0.23],
  arc: [0.117, 0.205],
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
  // Keep the original eye categories and draw order so old seeds keep their build.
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
  // These builds never rolled all the traits. Keep their saved keys stable.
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

/** Use the saved top and mouth to vary spacing and the eye line. */
export function botFace(seed: string, size: number): BotFace {
  const identity = faceTraits(seed);
  const design = DESIGNS[identity.build];
  const [width, height] = EYES[identity.eyeKind];
  const scale = (design.eyeScale ?? 1) * (size < 28 ? 1.14 : 1);
  const w = width * scale;
  const h = height * scale;
  const half = ((design.eyeGap ?? 0.29) + (TOPS.indexOf(identity.top) - 2) * 0.012) / 2;
  const y = (design.eyeY ?? 0.5) + (MOUTHS.indexOf(identity.mouthKind) - 3) * 0.009 - h / 2;
  const eyes = [0.5 - half, 0.5 + half].map((cx) => ({ x: cx - w / 2, y, w, h }));
  return { ...identity, design, eyes };
}
