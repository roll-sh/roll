/** Flat silhouettes around the hexagonal head. Paths use a 100 × 100 box.
 * Keep the order of the builds and traits stable for saved seeds. */
import type { HexProfile } from "./bot-hex";

export type EyeKind = "round" | "tall" | "wide" | "square" | "dot" | "sleepy" | "visor" | "cyclops" | "slant" | "arc" | "diamond" | "slash";
export type MouthKind = "none" | "line" | "smile" | "o" | "grill" | "dots";

export interface Shape {
  profile: HexProfile;
  body: string;
  eyes: readonly EyeKind[];
  eyeY: number;
  eyeGap: number;
  eyeScale: number;
  mouths?: readonly MouthKind[];
}

export const SHAPES = {
  lynx: {
    profile: [42, 16, 29, 79, 95, 23],
    body: "M10 50C8 39 5 17 10 10Q14 4 25 10L45 23H55L75 10Q86 4 90 10C95 17 92 39 90 50Z",
    eyes: ["slant", "tall", "round", "arc", "dot"],
    eyeY: 0.55,
    eyeGap: 0.32,
    eyeScale: 1,
    mouths: ["none", "smile", "line"],
  },
  bloom: {
    profile: [32, 19, 30, 65, 77, 18],
    body: "M50 14C68 -5 97 12 88 37C109 51 98 82 73 79C65 102 35 102 27 79C2 82 -9 51 12 37C3 12 32 -5 50 14Z",
    eyes: ["tall", "round", "arc", "square", "wide"],
    eyeY: 0.48,
    eyeGap: 0.28,
    eyeScale: 1.04,
  },
  orbit: {
    profile: [33, 20, 31, 69, 80, 22],
    body: "M8 67C-4 26 81 -18 93 33C105 74 20 118 8 67Z",
    eyes: ["tall", "round", "square", "slash", "dot"],
    eyeY: 0.49,
    eyeGap: 0.3,
    eyeScale: 1,
  },
  sprout: {
    profile: [40, 25, 37, 81, 96, 23],
    body: "M45 32Q46 4 75 4Q76 28 45 32Z",
    eyes: ["round", "tall", "arc", "dot", "wide"],
    eyeY: 0.6,
    eyeGap: 0.32,
    eyeScale: 0.96,
    mouths: ["smile", "none", "o"],
  },
  wisp: {
    profile: [33, 34, 47, 78, 94, 19],
    body: "M61 5C53 24 90 31 90 57C90 81 73 95 50 95S10 80 10 58C10 35 28 14 55 4Q64 1 61 5Z",
    eyes: ["tall", "slant", "round", "square", "visor"],
    eyeY: 0.57,
    eyeGap: 0.295,
    eyeScale: 0.96,
  },
  pixel: {
    profile: [34, 19, 30, 70, 81, 12],
    body: "M21 10H79V23H92V77H79V90H21V77H8V23H21Z",
    eyes: ["square", "tall", "wide", "visor", "diamond"],
    eyeY: 0.5,
    eyeGap: 0.32,
    eyeScale: 1,
  },
  moth: {
    profile: [23, 38, 43, 59, 68, 10],
    body: "M50 30C19 1 -11 15 10 52C-3 83 21 97 50 74C79 97 103 83 90 52C111 15 81 1 50 30Z",
    eyes: ["tall", "dot", "cyclops", "round", "diamond"],
    eyeY: 0.51,
    eyeGap: 0.265,
    eyeScale: 1,
  },
  jelly: {
    profile: [31, 18, 30, 60, 72, 17],
    body: "M8 53C8 22 25 7 50 7S92 22 92 53V76C92 94 75 96 68 84C64 76 63 95 50 95S36 76 32 84C25 96 8 94 8 76Z",
    eyes: ["round", "tall", "wide", "arc", "dot"],
    eyeY: 0.49,
    eyeGap: 0.26,
    eyeScale: 0.9,
  },
  spark: {
    profile: [27, 21, 33, 67, 79, 17],
    body: "M42 10Q50 -4 58 10Q68 32 90 42Q104 50 90 58Q68 68 58 90Q50 104 42 90Q32 68 10 58Q-4 50 10 42Q32 32 42 10Z",
    eyes: ["tall", "slash", "round", "diamond", "arc"],
    eyeY: 0.5,
    eyeGap: 0.24,
    eyeScale: 0.88,
  },
  rabbit: {
    profile: [40, 25, 37, 80, 95, 21],
    body: "M25 42C15 27 9 4 23 4C34 3 39 18 43 37ZM56 36C59 15 72 3 83 10C92 17 80 37 71 43Z",
    eyes: ["round", "tall", "dot", "arc", "wide"],
    eyeY: 0.6,
    eyeGap: 0.31,
    eyeScale: 0.94,
    mouths: ["o", "smile", "none"],
  },
  pulse: {
    profile: [25, 30, 34, 66, 70, 13],
    body: "M30 25Q30 5 50 5T70 25V30H75Q95 30 95 50T75 70H70V75Q70 95 50 95T30 75V70H25Q5 70 5 50T25 30H30Z",
    eyes: ["tall", "round", "cyclops", "square", "slash"],
    eyeY: 0.49,
    eyeGap: 0.25,
    eyeScale: 0.91,
  },
  rook: {
    profile: [36, 32, 36, 79, 88, 10],
    body: "M12 25Q12 12 25 12H32Q40 12 40 20V29H60V20Q60 12 68 12H75Q88 12 88 25V75Q88 88 75 88H25Q12 88 12 75Z",
    eyes: ["square", "wide", "tall", "slant", "round"],
    eyeY: 0.55,
    eyeGap: 0.3,
    eyeScale: 0.95,
  },
  glider: {
    profile: [30, 19, 47, 70, 77, 18],
    body: "M34 17Q50 0 66 17L92 56C103 73 92 87 76 84Q50 79 24 84C8 87 -3 73 8 56Z",
    eyes: ["slant", "tall", "visor", "round", "diamond"],
    eyeY: 0.535,
    eyeGap: 0.282,
    eyeScale: 0.96,
  },
  crown: {
    profile: [33, 40, 44, 74, 84, 12],
    body: "M10 72L5 34Q4 17 20 25L31 32L40 17Q50 1 60 17L69 32L80 25Q96 17 95 34L90 72Q88 88 72 88H28Q12 88 10 72Z",
    eyes: ["tall", "diamond", "arc", "wide", "round"],
    eyeY: 0.57,
    eyeGap: 0.295,
    eyeScale: 0.96,
  },
  satellite: {
    profile: [37, 20, 26, 88, 92, 24],
    body: "M57 25L68 8C75 -2 88 8 81 17L68 33Z",
    eyes: ["tall", "cyclops", "visor", "slash", "diamond"],
    eyeY: 0.545,
    eyeGap: 0.295,
    eyeScale: 1,
  },
  halo: {
    profile: [38, 20, 28, 72, 80, 20],
    body: "M4 50C4 3 96 3 96 50S4 97 4 50Z",
    eyes: ["arc", "round", "tall", "dot", "wide"],
    eyeY: 0.49,
    eyeGap: 0.32,
    eyeScale: 0.98,
    mouths: ["smile", "o", "none"],
  },
  crab: {
    profile: [45, 25, 35, 78, 86, 24],
    body: "M21 36V22a9 9 0 0 1 18 0V36ZM61 36V22a9 9 0 0 1 18 0V36Z",
    eyes: ["tall", "round", "square", "wide", "slant"],
    eyeY: 0.545,
    eyeGap: 0.35,
    eyeScale: 0.99,
  },
  bolt: {
    profile: [27, 25, 40, 60, 75, 12],
    body: "M26 27Q31 13 47 13H80Q98 13 92 30L74 73Q69 87 53 87H20Q2 87 8 70Z",
    eyes: ["slant", "tall", "visor", "wide", "diamond"],
    eyeY: 0.49,
    eyeGap: 0.27,
    eyeScale: 0.92,
  },
  rotor: {
    profile: [27, 24, 36, 70, 84, 15],
    body: "M22 40C17 6 59 -8 75 25C110 36 94 87 61 81C33 110 -9 69 22 40Z",
    eyes: ["slash", "tall", "round", "diamond", "cyclops"],
    eyeY: 0.51,
    eyeGap: 0.272,
    eyeScale: 0.96,
  },
  crescent: {
    profile: [24, 54, 60, 74, 87, 11],
    body: "M64 6C29 -3 4 21 4 51C4 76 25 96 50 96C72 96 90 82 96 58Q97 51 91 54C64 67 43 31 66 12Q71 7 64 6Z",
    eyes: ["arc", "tall", "round", "wide", "diamond"],
    eyeY: 0.64,
    eyeGap: 0.242,
    eyeScale: 0.83,
  },
  stack: {
    profile: [34, 10, 18, 80, 90, 16],
    body: "M9 29Q9 9 30 9H70Q91 9 91 29Q91 43 82 50Q91 57 91 71Q91 91 70 91H30Q9 91 9 71Q9 57 18 50Q9 43 9 29Z",
    eyes: ["tall", "slant", "round", "square", "wide"],
    eyeY: 0.49,
    eyeGap: 0.29,
    eyeScale: 1,
  },
  saucer: {
    profile: [32, 8, 24, 54, 64, 20],
    body: "M24 47Q50 56 76 47C110 56 102 74 73 80Q50 99 27 80C-2 74 -10 56 24 47Z",
    eyes: ["tall", "round", "wide", "slant", "visor"],
    eyeY: 0.385,
    eyeGap: 0.26,
    eyeScale: 0.88,
  },
  nova: {
    profile: [30, 27, 42, 69, 78, 14],
    body: "M40 11Q50 -2 60 11L71 28L89 33Q104 37 94 51L81 66L82 83Q83 98 68 92L50 85L32 92Q17 98 18 83L19 66L6 51Q-4 37 11 33L29 28Z",
    eyes: ["slash", "round", "tall", "arc", "dot"],
    eyeY: 0.505,
    eyeGap: 0.273,
    eyeScale: 0.93,
  },
  petal: {
    profile: [32, 23, 36, 69, 87, 20],
    body: "M7 56C7 17 48 7 82 7Q93 7 93 18C93 58 84 93 46 93C22 93 7 78 7 56Z",
    eyes: ["tall", "arc", "diamond", "round", "slant"],
    eyeY: 0.54,
    eyeGap: 0.29,
    eyeScale: 0.97,
  },
} satisfies Record<string, Shape>;

export type ShapeKind = keyof typeof SHAPES;
export const SHAPE_KINDS = Object.keys(SHAPES) as ShapeKind[];
