import { expect, it } from "vitest";
import { commandName } from "./agents-commands";
import { HOLD_MS, readingOrder, seatTiles, stillFramed, swapSeats, type Seats, type Tile } from "./agents-steady";

const GAP = 10;
const tile = (name: string, id = name, h = 100): Tile => ({ key: `m:${id}`, name, h });
const tops = [0, 0, 0];
/** Where everyone sits: key → "column:y". */
function at(s: Seats): Record<string, string> {
  const out: Record<string, string> = {};
  s.columns.forEach((col, c) => {
    let y = s.tops[c].v;
    for (const seat of col) {
      if (seat.left === undefined) out[seat.key] = `${c}:${y}`;
      y += seat.h.v + GAP;
    }
  });
  return out;
}

it("keeps every machine of a fleet in its seat while others leave, come back and are replaced", () => {
  const names = ["a", "b", "c", "d", "e", "f", "g"];
  const first = seatTiles(null, names.map((n) => tile(n)), tops, GAP, 0);
  const was = at(first);
  expect(was).toMatchObject({ "m:a": "0:0", "m:b": "1:0", "m:c": "2:0", "m:d": "0:110", "m:g": "0:220" });

  // `b` is deleted: nobody moves. Made again under its name (another id), it has its seat back, before
  // an unrelated new one that came first in the list.
  const gone = seatTiles(first, names.filter((n) => n !== "b").map((n) => tile(n)), tops, GAP, 1000);
  const { "m:b": seat, ...rest } = was;
  expect(at(gone)).toEqual(rest);
  const back = seatTiles(gone, [...names.filter((n) => n !== "b").map((n) => tile(n)), tile("b", "b2")], tops, GAP, 2000);
  expect(at(back)).toEqual({ ...rest, "m:b2": seat });

  // Asleep it says less: the ones under it wait before they move up.
  const short = seatTiles(first, names.map((n) => tile(n, n, n === "a" ? 60 : 100)), tops, GAP, 1000);
  expect(at(short)).toEqual(was);
  expect(at(seatTiles(short, names.map((n) => tile(n, n, n === "a" ? 60 : 100)), tops, GAP, 1000 + HOLD_MS))["m:d"]).toBe("0:70");

  // Nobody took `b`'s seat: the last one does, and only it moves.
  const later = at(seatTiles(gone, names.filter((n) => n !== "b").map((n) => tile(n)), tops, GAP, 1000 + HOLD_MS));
  expect(later).toEqual({ ...rest, "m:g": seat });
});

it("trades two tiles' seats when one is dragged onto the other, and the order it saves fills the same way again", () => {
  const names = ["a", "b", "c", "d", "e"];
  const first = seatTiles(null, names.map((n) => tile(n)), tops, GAP, 0);
  const was = at(first);
  const swapped = swapSeats(first, "m:a", "m:e");
  expect(at(swapped)).toEqual({ ...was, "m:a": was["m:e"], "m:e": was["m:a"] });
  const order = readingOrder(swapped, GAP);
  expect(at(seatTiles(null, order.map((k) => tile(k.slice(2))), tops, GAP, 0))).toEqual(at(swapped));
});

it("leaves the view alone while it still frames the canvas", () => {
  const goal = { x: 100, y: 100, k: 0.8 };
  const r = { x: 0, y: 0, w: 1000, h: 800 };
  const fit = { x: 60, y: 60, k: 0.85, all: true };
  expect(stillFramed(goal, fit, r, 1200, 900)).toBe(true);
  // A row more than the screen shows, or a canvas that would read much bigger.
  expect(stillFramed(goal, { ...fit, k: 0.7 }, { ...r, h: 1100 }, 1200, 900)).toBe(false);
  expect(stillFramed(goal, { ...fit, k: 1 }, { ...r, w: 500, h: 400 }, 1200, 900)).toBe(false);
});

it.each([
  ["bash -c 'cargo test -p roll'", "cargo test -p roll"],
  [`/bin/bash -lc "cd app && pnpm build"`, "pnpm build"],
  ["bash -c 'echo B''EG; cargo clippy; echo E''ND'", "cargo clippy; echo E''ND"],
  ["claude /login", "claude /login"],
  ["bash", "bash"],
  ["bash -c 'echo hi'", "echo hi"],
])("names the command, not the shell around it: %s", (title, name) => expect(commandName(title)).toBe(name));
