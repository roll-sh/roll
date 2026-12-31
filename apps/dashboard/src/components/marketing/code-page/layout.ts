import type { BotColor } from "@/lib/bot-color";
import { clamp } from "../building/ticker";
import { WORD_HEIGHT, wordWidth } from "./block";
import type { CrewId } from "./pusher";

type Row = readonly (readonly [word: string, color: BotColor])[];
const WIDE: readonly Row[] = [
  [["Git", "teal"], ["hosting", "violet"]],
  [["that", "yellow"], ["keeps", "pink"], ["up", "blue"]],
  [["with", "green"], ["your", "violet"], ["agents.", "teal"]],
];
const TALL: readonly Row[] = [
  [["Git", "teal"]],
  [["hosting", "violet"], ["that", "yellow"]],
  [["keeps", "pink"], ["up", "blue"], ["with", "green"]],
  [["your", "violet"], ["agents.", "teal"]],
];

/** Where the bots are: how far down the sky, and how big. */
type Seat = readonly [id: CrewId, right: boolean, down: number, size: number];
const SEATS_WIDE: readonly Seat[] = [
  ["pip", false, 0.15, 0.9],
  ["rex", false, 0.42, 0.78],
  ["kit", false, 0.76, 1.3],
  ["nova", true, 0.2, 1.24],
  ["juno", true, 0.55, 0.96],
  ["bit", true, 0.82, 0.8],
];
const SEATS_TALL: readonly Seat[] = [
  ["pip", false, 0.025, 0.86],
  ["kit", false, 0.155, 0.8],
  ["nova", true, 0.03, 0.84],
  ["juno", true, 0.165, 0.8],
];

/** A place on main for a change, by its middle. */
export interface Slot {
  x: number;
  y: number;
  w: number;
  h: number;
  /** On top of the headline, where nothing stands on it yet. */
  top: boolean;
}
export interface Word {
  text: string;
  color: BotColor;
  x: number;
  y: number;
  w: number;
  row: number;
}
export interface Layout {
  w: number;
  h: number;
  wide: boolean;
  /** Main: what everything stands on. */
  floor: number;
  /** The headline, from its left edge. */
  left: number;
  across: number;
  wordHeight: number;
  changeHeight: number;
  /** The queue's line. */
  line: number;
  words: Word[];
  /** In the order they fill. */
  slots: Slot[];
  bots: { id: CrewId; right: boolean; x: number; y: number; size: number }[];
}

/** The page's header lies over the first screen. */
const HEADER = 64;
/** How the two layers on top split up, by how many gaps the headline leaves, so the last batch is a full one. */
const TOP = [
  [0.35, 0.33, 0.32],
  [0.56, 0.44],
  [0.22, 0.27, 0.24, 0.27],
];

/** Where everything is on a screen this big, whose floor is `floor` px down. */
export function layOut(c: CanvasRenderingContext2D, w: number, h: number, floor: number): Layout {
  const wide = w >= 900;
  const rows = wide ? WIDE : TALL;
  const n = rows.length;
  const widths = rows.map((row) => row.map(([word]) => wordWidth(c, word)));
  const longest = Math.max(...widths.map((row) => row.reduce((a, b) => a + b)));
  // As big as the width takes, with room above for two layers of changes, the queue and its line.
  const size = Math.min((wide ? Math.min(w * 0.66, 1040) : Math.min(w - 28, 640)) / longest, (floor - HEADER - (wide ? 64 : 112)) / (n + 1.62) / WORD_HEIGHT);
  const wordHeight = Math.round(size * WORD_HEIGHT);
  const changeHeight = Math.max(wide ? 44 : 38, Math.round(wordHeight * 0.5));
  const across = longest * size;
  const left = (w - across) / 2;

  const words: Word[] = [];
  const gaps: (Slot & { order: number })[] = [];
  rows.forEach((row, i) => {
    const up = n - 1 - i;
    const y = floor - (up + 0.5) * wordHeight;
    let x = left;
    row.forEach(([text, color], j) => {
      const own = widths[i][j] * size;
      words.push({ text, color, x: x + own / 2, y, w: own, row: up });
      x += own;
    });
    const gap = left + across - x;
    if (gap <= 92) return;
    const at = { x: x + gap / 2, w: gap, top: false };
    if (wordHeight >= 88 && gap > 140) {
      gaps.push({ ...at, y: y + wordHeight / 4, h: wordHeight / 2, order: up }, { ...at, y: y - wordHeight / 4, h: wordHeight / 2, order: up + 0.5 });
    } else gaps.push({ ...at, y, h: wordHeight, order: up });
  });
  const slots: Slot[] = gaps.sort((a, b) => a.order - b.order);
  const layers = wide ? [[0.3, 0.37, 0.33], TOP[slots.length % 3]] : [[0.46, 0.54], [0.55, 0.45]];
  layers.forEach((layer, i) => {
    let x = left;
    for (const share of layer) {
      slots.push({ x: x + (across * share) / 2, y: floor - n * wordHeight - (i + 0.5) * changeHeight, w: across * share, h: changeHeight, top: true });
      x += across * share;
    }
  });

  const s = wide ? clamp(w * 0.148, 130, 230) : clamp(w * 0.25, 84, 150);
  const bots = (wide ? SEATS_WIDE : SEATS_TALL).map(([id, right, down, k]) => {
    const size = s * k;
    const out = size * (wide ? 0.3 : 0.16);
    return { id, right, size, x: right ? w - out : out, y: HEADER + (floor - HEADER) * down + size * 0.1 };
  });
  return { w, h, wide, floor, left, across, wordHeight, changeHeight, line: floor - n * wordHeight - 2 * changeHeight - (wide ? 24 : 18), words, slots, bots };
}
