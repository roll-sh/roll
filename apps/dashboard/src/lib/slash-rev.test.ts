import { expect, it } from "vitest";
import { slashSplits } from "./slash-rev";

it("splits a GitHub-shaped address the other ways, the branch a segment longer each time, at most four", () => {
  expect(slashSplits("feature", "login/src/a.ts")).toEqual([
    { rev: "feature/login", path: "src/a.ts" },
    { rev: "feature/login/src", path: "a.ts" },
    { rev: "feature/login/src/a.ts", path: "" },
  ]);
  expect(slashSplits("main", "")).toEqual([]);
  expect(slashSplits("a", "b/c/d/e/f/g")).toHaveLength(4);
});
