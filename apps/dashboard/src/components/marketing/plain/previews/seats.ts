import { BOTS, type Bot } from "../../bots";

export const ROWS = 6;
export const ACROSS = 10;
export const SEATS = ROWS * ACROSS;

/** Who is in a seat: one of the bots, somebody who paid, or nobody. */
export type Sitter = Bot | "person" | null;

/** How high the hall is for a width of 1. */
export const HIGH = 0.56;

/** Where a seat is in a hall 1 wide, seen from the screen: the first row is the last and the largest. */
export function seatAt(i: number) {
  const row = Math.floor(i / ACROSS);
  const c = (i % ACROSS) - (ACROSS - 1) / 2;
  const wide = 0.7 + (0.27 * row) / (ROWS - 1);
  const size = wide / ACROSS;
  return { x: 0.5 + c * size, y: 0.065 + row * 0.074 + row * row * 0.0023 - c * c * 0.0011, size };
}

const PAID = [3, 4, 12, 15, 16, 23, 24, 25, 31, 37, 44, 45, 46, 52];
/** Who comes to the real hall while you're looking. */
const LATE = [14, 34, 35, 27, 53, 22, 13, 43];

/** The real hall, with `late` more people in it than when the copy was made. */
export const real = (late = 0): Sitter[] => {
  const paid = new Set([...PAID, ...LATE.slice(0, late)]);
  return Array.from({ length: SEATS }, (_, i) => (paid.has(i) ? "person" : null));
};
export const LATECOMERS = LATE.length;

const ALL = Object.values(BOTS);
/** The bot for a seat: never the same one twice in a row. */
export const botFor = (i: number): Bot => ALL[(i * 5 + Math.floor(i / ACROSS) * 2) % ALL.length];

export const count = (hall: readonly Sitter[], who: "bots" | "people") => hall.filter((s) => s && (s === "person") === (who === "people")).length;
