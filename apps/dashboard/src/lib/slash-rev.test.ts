import { expect, it } from "vitest";
import { slashPick } from "./slash-rev";

it("finds the branch a GitHub-shaped address names at any depth, a branch before a tag", () => {
  expect(slashPick("feature", "login/src/a.ts", ["feature/login"])).toEqual({ rev: "feature/login", path: "src/a.ts" });
  expect(slashPick("a", "b/c/d/e/f/g.ts", ["a/b/c/d/e/f"])).toEqual({ rev: "a/b/c/d/e/f", path: "g.ts" });
  expect(slashPick("rel", "v1/x", ["refs/tags/rel/v1", "rel/v1/x"])).toEqual({ rev: "rel/v1/x", path: "" });
  expect(slashPick("rel", "v1/x", ["refs/tags/rel/v1"])).toEqual({ rev: "rel/v1", path: "x" });
  expect(slashPick("main", "src", ["main"])).toBeNull();
  expect(slashPick("feat", "loginx", ["feat/login"])).toBeNull();
});
