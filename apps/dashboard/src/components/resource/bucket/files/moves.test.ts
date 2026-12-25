import { expect, test } from "vitest";
import type { MovePlan } from "@/lib/storage-api";
import { about, wrongName } from "./moves";

const plan = (over: Partial<MovePlan>): MovePlan => ({ files: 3, bytes: 9, joins: false, taken: 0, taken_more: false, undo: true, opens: false, rules: { goes: {}, stays: [] }, links: 0, ...over });
const says = (over: Partial<MovePlan>, ask: { from: string; to: string; copy?: boolean }) => about(plan(over), { copy: false, ...ask }).map((s) => (s.bad ? "! " : "") + s.text);

test("before a folder moves, it says what stops, what joins, what stays private, and what anyone could open", () => {
  const move = { from: "reviews/", to: "archive/reviews/" };
  expect(says({}, move)).toEqual(["Links, addresses and apps that use the old names stop finding these files."]);
  expect(says({}, { ...move, copy: true })).toEqual([]);
  expect(says({ joins: true }, move)[1]).toBe("There's a folder called reviews there already. These files join it.");
  expect(says({ rules: { goes: { [move.to]: "private" }, stays: [move.from] } }, move)[1]).toBe("It stays private. The old name stays private too.");
  // The one thing nobody may miss comes last, and so does not knowing it.
  expect(says({ opens: true, undo: false }, move).slice(1)).toEqual(["! It can't be undone: these are more files than roll remembers.", "! Anyone could open these files there. Now only people and apps with access can."]);
  expect(says({ opens: null }, move).at(-1)).toMatch(/^! roll can't tell whether anyone could open these files there/);
});

test("a folder can't go into itself, nor over the one it's in", () => {
  expect(wrongName("a/b/", "a/b/c/b/", false)).toBe("A folder can't go into itself");
  expect(wrongName("a/b/", "a/", false)).toBe("It's in that folder. Give it another name");
  expect(wrongName("a/b/", "a/bc/", false)).toBeUndefined();
  expect(wrongName("a/b/", "a/b/", true)).toMatch(/Give the copy another name/);
});
