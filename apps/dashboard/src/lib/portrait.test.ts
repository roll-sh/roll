import { expect, it } from "vitest";
import { blocksOf } from "./portrait";

const drawn = (name: string) => {
  const { cells, hue } = blocksOf(name);
  return [hue, ...Array.from({ length: 5 }, (_, y) => cells.slice(y * 5, y * 5 + 5).map((c) => (c ? "#" : ".")).join(""))];
};

it("keeps a name's picture: people know each other by it", () => {
  expect(drawn("acme")).toMatchInlineSnapshot(`
    [
      258,
      ".###.",
      "#####",
      ".#.#.",
      ".#.#.",
      "##.##",
    ]
  `);
  expect(drawn("Acme")).toEqual(drawn("acme"));
});

it("gives different names different pictures", () => {
  const names = Array.from({ length: 1000 }, (_, i) => `person-${i}`);
  expect(new Set(names.map((n) => drawn(n).join())).size).toBeGreaterThan(950);
});
