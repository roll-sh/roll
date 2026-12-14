/**
 * The head is a hexagon. In some silhouettes it's a dark faceplate set into a larger
 * body, in others it carries e.g. ears or a pair of wings. All paths use a 100 × 100 box.
 * Only eyes and mouths with room for their motion are offered for each shape.
 */
import type { HexProfile } from "./bot-hex";

export type EyeKind = "round" | "tall" | "wide" | "square" | "dot" | "sleepy" | "visor" | "cyclops" | "slant" | "arc" | "diamond" | "slash";
export type MouthKind = "none" | "line" | "smile" | "o" | "grill" | "dots";

export interface Shape {
  profile: HexProfile;
  body: string;
  inset?: boolean;
  detail?: string;
  shell?: string;
  eyes: readonly EyeKind[];
  eyeY: number;
  eyeGap: number;
  eyeScale: number;
  mouths?: readonly MouthKind[];
  mouthY?: number;
}

export const SHAPES = {
  lynx: {
    profile: [39, 20, 36, 77, 97, 11],
    body: "M12 55V13Q12 6 18 10L45 31H55L82 10Q88 6 88 13V55Z",
    detail: "M19 23L31 31L19 37Z M81 23L69 31L81 37Z",
    eyes: ["slant", "tall", "round", "arc", "dot"],
    eyeY: 0.53,
    eyeGap: 0.33,
    eyeScale: 0.9,
    mouths: ["none", "smile", "line"],
    mouthY: 0.75,
  },
  bloom: {
    profile: [26, 24, 35, 65, 76, 12],
    inset: true,
    body: "M50 14C60 -6 88 8 81 30C104 29 104 70 81 70C88 92 60 106 50 86C40 106 12 92 19 70C-4 70 -4 30 19 30C12 8 40 -6 50 14Z",
    eyes: ["tall", "round", "arc", "square", "wide"],
    eyeY: 0.5,
    eyeGap: 0.22,
    eyeScale: 0.74,
  },
  orbit: {
    profile: [33, 11, 26, 71, 90, 13],
    body: "M18 45C-27 90 31 94 85 54C106 38 102 20 72 28L75 35C99 30 88 48 54 62C23 75 -5 76 18 55Z",
    shell: "M12 64C30 67 74 52 88 40L88 48C73 60 29 75 12 71Z",
    eyes: ["tall", "round", "square", "slash", "dot"],
    eyeY: 0.37,
    eyeGap: 0.222,
    eyeScale: 0.75,
  },
  sprout: {
    profile: [40, 30, 42, 81, 98, 17],
    body: "M52 40H45C46 24 48 4 77 5Q79 28 53 30Z M41 31C38 14 26 11 15 13Q18 32 41 31Z",
    eyes: ["round", "tall", "arc", "dot", "wide"],
    eyeY: 0.57,
    eyeGap: 0.32,
    eyeScale: 0.88,
    mouths: ["smile", "none", "o"],
    mouthY: 0.77,
  },
  wisp: {
    profile: [27, 38, 53, 80, 89, 13],
    inset: true,
    body: "M47 3C74 13 79 35 75 43Q84 39 85 28C109 62 83 96 53 96C21 97 4 78 8 52C11 37 22 32 25 19Q35 26 33 37C44 31 52 16 47 3Z",
    eyes: ["tall", "slant", "round", "square", "visor"],
    eyeY: 0.65,
    eyeGap: 0.235,
    eyeScale: 0.76,
  },
  pixel: {
    profile: [30, 27, 36, 66, 75, 0],
    inset: true,
    body: "M43 7H57V20H78V29H89V42H97V62H89V77H78V87H66V79H34V87H22V77H11V62H3V42H11V29H22V20H43Z",
    eyes: ["square", "tall", "wide", "visor", "diamond"],
    eyeY: 0.51,
    eyeGap: 0.255,
    eyeScale: 0.8,
  },
  moth: {
    profile: [20, 18, 31, 66, 79, 9],
    body: "M24 33C16 26 9 17 5 20C-2 26 4 46 14 52Q1 65 12 79Q18 86 25 70Z M76 33C84 26 91 17 95 20C102 26 96 46 86 52Q99 65 88 79Q82 86 75 70Z M44 26Q25 -2 23 12Q22 17 44 26Z M56 26Q75 -2 77 12Q78 17 56 26Z",
    eyes: ["tall", "dot", "cyclops", "round", "diamond"],
    eyeY: 0.48,
    eyeGap: 0.18,
    eyeScale: 0.77,
  },
  jelly: {
    profile: [31, 21, 30, 57, 65, 13],
    inset: true,
    body: "M9 53C9 -8 91 -8 91 53V74Q91 87 82 87Q73 87 73 76Q73 70 68 70Q63 70 63 77V82Q63 96 51 96Q38 96 38 82V77Q38 70 33 70Q28 70 28 77Q28 87 19 87Q9 87 9 74Z",
    eyes: ["round", "tall", "wide", "arc", "dot"],
    eyeY: 0.43,
    eyeGap: 0.265,
    eyeScale: 0.76,
  },
  spark: {
    profile: [23, 26, 37, 63, 74, 10],
    inset: true,
    body: "M46 7Q50 -1 54 7C63 28 72 37 93 46Q101 50 93 54C72 63 63 72 54 93Q50 101 46 93C37 72 28 63 7 54Q-1 50 7 46C28 37 37 28 46 7Z",
    eyes: ["tall", "slash", "round", "diamond", "arc"],
    eyeY: 0.5,
    eyeGap: 0.205,
    eyeScale: 0.73,
  },
  rabbit: {
    profile: [38, 32, 45, 79, 98, 15],
    body: "M27 44Q11 6 26 5Q37 3 43 40Z M57 42Q57 13 73 10Q89 10 71 43Z",
    eyes: ["round", "tall", "dot", "arc", "wide"],
    eyeY: 0.59,
    eyeGap: 0.3,
    eyeScale: 0.84,
    mouths: ["o", "smile", "none"],
    mouthY: 0.79,
  },
  pulse: {
    profile: [22, 12, 24, 76, 88, 10],
    body: "M13 30A5 5 0 0 1 23 30V70A5 5 0 0 1 13 70Z M77 30A5 5 0 0 1 87 30V70A5 5 0 0 1 77 70Z M1 43A4 4 0 0 1 9 43V57A4 4 0 0 1 1 57Z M91 43A4 4 0 0 1 99 43V57A4 4 0 0 1 91 57Z",
    eyes: ["tall", "round", "cyclops", "square", "slash"],
    eyeY: 0.49,
    eyeGap: 0.19,
    eyeScale: 0.76,
  },
  rook: {
    profile: [37, 31, 39, 64, 67, 6],
    body: "M13 18Q13 14 17 14H29Q33 14 33 18V29H41V14Q41 10 45 10H55Q59 10 59 14V29H67V18Q67 14 71 14H83Q87 14 87 18V63Q87 68 82 68H18Q13 68 13 63Z M14 74H86Q90 74 90 78V86Q90 90 86 90H14Q10 90 10 86V78Q10 74 14 74Z",
    eyes: ["square", "wide", "tall", "slant", "round"],
    eyeY: 0.505,
    eyeGap: 0.28,
    eyeScale: 0.85,
  },
  glider: {
    profile: [24, 18, 29, 69, 87, 7],
    body: "M19 32L4 18Q1 15 1 21Q2 35 19 46Z M81 32L96 18Q99 15 99 21Q98 35 81 46Z M20 53L3 41Q6 60 20 65Z M80 53L97 41Q94 60 80 65Z M20 72L8 65Q11 77 26 82Z M80 72L92 65Q89 77 74 82Z",
    eyes: ["slant", "tall", "visor", "round", "diamond"],
    eyeY: 0.47,
    eyeGap: 0.215,
    eyeScale: 0.79,
  },
  crown: {
    profile: [29, 39, 49, 71, 80, 9],
    inset: true,
    body: "M13 77L6 27Q5 21 11 24L31 37L46 10Q50 4 54 10L69 37L89 24Q95 21 94 27L87 77Q86 82 81 83L56 90Q50 92 44 90L19 83Q14 82 13 77Z",
    eyes: ["tall", "diamond", "arc", "wide", "round"],
    eyeY: 0.595,
    eyeGap: 0.25,
    eyeScale: 0.77,
  },
  satellite: {
    profile: [24, 23, 34, 69, 81, 8],
    body: "M3 33L20 26V50H3Z M3 56H20V80L3 73Z M97 33L80 26V50H97Z M97 56H80V80L97 73Z M44 11A6 6 0 1 1 56 11V16H44Z",
    eyes: ["tall", "cyclops", "visor", "slash", "diamond"],
    eyeY: 0.515,
    eyeGap: 0.21,
    eyeScale: 0.79,
  },
  halo: {
    profile: [37, 37, 49, 81, 97, 12],
    body: "M16 20C16 1 84 1 84 20C84 35 16 35 16 20ZM28 19C28 25 72 25 72 19C72 12 28 12 28 19Z",
    eyes: ["arc", "round", "tall", "dot", "wide"],
    eyeY: 0.59,
    eyeGap: 0.29,
    eyeScale: 0.84,
    mouths: ["smile", "o", "none"],
    mouthY: 0.79,
  },
  crab: {
    profile: [30, 32, 44, 75, 86, 10],
    body: "M19 41Q-3 47 3 22L11 29L15 15Q31 20 24 37Z M81 41Q103 47 97 22L89 29L85 15Q69 20 76 37Z M13 49Q0 49 1 60L13 58Z M14 63Q1 65 6 76L19 71Z M22 77Q10 80 17 89L30 82Z M87 49Q100 49 99 60L87 58Z M86 63Q99 65 94 76L81 71Z M78 77Q90 80 83 89L70 82Z",
    eyes: ["tall", "round", "square", "wide", "slant"],
    eyeY: 0.57,
    eyeGap: 0.235,
    eyeScale: 0.8,
  },
  bolt: {
    profile: [26, 29, 39, 61, 71, 7],
    inset: true,
    body: "M55 5Q62 -1 61 8L59 23H91Q97 23 93 30L80 50V59Q80 66 73 69L59 75L45 95Q38 101 39 92L41 77H9Q3 77 7 70L20 50V41Q20 34 27 31L41 25Z",
    eyes: ["slant", "tall", "visor", "wide", "diamond"],
    eyeY: 0.5,
    eyeGap: 0.206,
    eyeScale: 0.74,
  },
  rotor: {
    profile: [23, 23, 36, 64, 77, 9],
    body: "M17 43L46 17Q60 5 77 14Q67 0 46 3Q13 7 17 43Z M83 57L54 83Q40 95 23 86Q33 100 54 97Q87 93 83 57Z M57 17L83 46Q95 60 86 77Q100 67 97 46Q93 13 57 17Z M43 83L17 54Q5 40 14 23Q0 33 3 54Q7 87 43 83Z",
    eyes: ["slash", "tall", "round", "diamond", "cyclops"],
    eyeY: 0.5,
    eyeGap: 0.195,
    eyeScale: 0.76,
  },
  crescent: {
    profile: [24, 22, 32, 58, 69, 12],
    body: "M65 6C27 -1 3 24 4 53C6 82 31 98 55 95C79 92 92 75 95 55C81 76 52 83 31 66C12 48 27 13 65 6Z M79 8Q79 6 81 8Q83 19 94 22Q96 23 94 24Q83 27 81 38Q80 40 79 38Q75 27 65 24Q63 23 65 22Q75 19 79 8Z",
    eyes: ["arc", "tall", "round", "wide", "diamond"],
    eyeY: 0.45,
    eyeGap: 0.208,
    eyeScale: 0.77,
  },
  stack: {
    profile: [43, 4, 22, 43, 61, 10],
    body: "M9 49L45 64Q50 66 55 64L91 49V58Q91 62 87 64L55 77Q50 79 45 77L13 64Q9 62 9 58Z M9 68L45 83Q50 85 55 83L91 68V77Q91 81 87 83L55 96Q50 98 45 96L13 83Q9 81 9 77Z",
    eyes: ["tall", "slant", "round", "square", "wide"],
    eyeY: 0.32,
    eyeGap: 0.29,
    eyeScale: 0.85,
  },
  saucer: {
    profile: [30, 9, 24, 54, 60, 14],
    body: "M16 54Q50 65 84 54L96 64Q100 68 94 71Q50 93 6 71Q0 68 4 64Z",
    detail: "M19 64H30V70H19Z M44 68H56V74H44Z M70 64H81V70H70Z",
    eyes: ["tall", "round", "wide", "slant", "visor"],
    eyeY: 0.34,
    eyeGap: 0.24,
    eyeScale: 0.81,
  },
  nova: {
    profile: [25, 24, 35, 65, 76, 10],
    inset: true,
    body: "M44 4H56L59 19L73 9L82 16L77 31L93 30L97 41L84 50L97 59L93 70L77 69L82 84L73 91L59 81L56 96H44L41 81L27 91L18 84L23 69L7 70L3 59L16 50L3 41L7 30L23 31L18 16L27 9L41 19Z",
    eyes: ["slash", "round", "tall", "arc", "dot"],
    eyeY: 0.5,
    eyeGap: 0.21,
    eyeScale: 0.76,
  },
  petal: {
    profile: [28, 28, 44, 72, 91, 9],
    body: "M17 48Q9 38 2 38Q3 74 33 86L17 68Z M83 48Q91 38 98 38Q97 74 67 86L83 68Z M24 34Q22 23 14 15Q28 15 36 26Z M76 34Q78 23 86 15Q72 15 64 26Z M42 21L50 5L58 21L50 17Z",
    eyes: ["tall", "arc", "diamond", "round", "slant"],
    eyeY: 0.575,
    eyeGap: 0.23,
    eyeScale: 0.79,
  },
} satisfies Record<string, Shape>;

export type ShapeKind = keyof typeof SHAPES;
export const SHAPE_KINDS = Object.keys(SHAPES) as ShapeKind[];
