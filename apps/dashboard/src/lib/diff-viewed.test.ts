import { expect, it } from "vitest";
import { markViewed, viewedState } from "./diff-viewed";

/** A file marked Viewed stays viewed until a newer revision changes its diff (GitHub's). */
it("keeps a file viewed until its diff changes", () => {
  const f = { path: "src/a.ts", patch: "@@ -1 +1 @@\n-a\n+b", additions: 1, deletions: 1 };
  const map = markViewed({}, f, true);
  expect(viewedState(map, f)).toBe("viewed");
  expect(viewedState(map, { ...f, patch: "@@ -1 +1 @@\n-a\n+c" })).toBe("changed");
  expect(viewedState(markViewed(map, f, false), f)).toBeNull();
  expect(viewedState(map, { ...f, path: "src/b.ts" })).toBeNull();
});
