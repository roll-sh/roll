import { expect, test } from "vitest";
import { together, type Gone } from "./gone";

const file = (path: string, at: number, more: Partial<Gone> = {}): Gone => ({ key: `${path}\n${at}`, path, at, bytes: 1, ...more });

test("a folder that was deleted is one, and other files stay their own", () => {
  const list = together([
    file("logs/2026/a.txt", 9_000),
    file("logs/2026/11/b.txt", 8_400),
    file("logo.svg", 8_300, { replaced: true }),
    file("logs/2026/c.txt", 7_900),
    file("logs/old.txt", 5_000),
  ]);
  expect(list.map((x) => ("files" in x ? [x.folder, x.files.length, x.from, x.to] : x.path))).toEqual([["logs/2026/", 3, 7_900, 9_000], "logo.svg", "logs/old.txt"]);
});

test("folders deleted in one go are one each", () => {
  const list = together([file("a/1", 100), file("b/x/1", 100), file("a/2", 100), file("b/x/2", 100), file("root", 100)]);
  expect(list.map((x) => ("files" in x ? x.folder : x.path)).sort()).toEqual(["a/", "b/x/", "root"]);
});
