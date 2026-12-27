import { describe, expect, it } from "vitest";
import { fileDiff } from "@/test/fixtures";
import { fileLines, parsePatch, patchRows, splitRows } from "./diff";
import { drawing, withFirst } from "./diff-later";
import { diffPrint, markViewed, viewedState } from "./diff-viewed";

const added = (path: string, lines: number, width = 20) =>
  fileDiff({ path, additions: lines, deletions: 0, patch: `@@ -0,0 +1,${lines} @@\n${Array.from({ length: lines }, (_, i) => `+${String(i).padEnd(width, ".")}`).join("\n")}\n` });

describe("patchRows", () => {
  it("counts the rows a patch will have, in both layouts", () => {
    const patches = [
      "",
      "--- a/x\n+++ b/x\n@@ -1,3 +1,4 @@\n one\n-two\n+TWO\n+extra\n three\n",
      "@@ -1,2 +1,2 @@\n--- old\n+++ new\n ok\n@@ -9,3 +9,2 @@\n-a\n-b\n+c\n\n d\n \n",
      "@@ -1 +1 @@\n-a\n\\ No newline at end of file\n+b\n\\ No newline at end of file\n",
      "@@ -1,2 +1,2 @@\n+first\n-then\n-gone\n+last\n",
      "@@ -0,0 +1,2 @@\n+a\n+b\n",
    ];
    for (const p of patches) {
      const lines = parsePatch(p);
      const more = fileLines(p, null, false, true).length > lines.length;
      expect(patchRows(p)).toEqual({ unified: lines.length, split: splitRows(lines).length, more });
    }
  });
});

describe("a large diff's page", () => {
  it("sends a small diff as it is", () => {
    const files = [added("a.ts", 50), added("long.lock", 3_000)];
    expect(withFirst(files)).toBe(files);
    expect(drawing(files.slice(0, 1))).toEqual({ first: 1, whole: true });
  });

  it("sends a large one's first files, and of the others all but their lines", () => {
    const files = [added("a.lock", 5_000, 60), ...Array.from({ length: 60 }, (_, i) => added(`src/${i}.ts`, 100, 100))];
    const sent = withFirst(files);
    // Folded until it's opened: it doesn't take the room of the ones on screen.
    expect(sent[0]).toMatchObject({ path: "a.lock", additions: 5_000, patch: null, later: { unified: 5_001 } });
    expect(sent[1].patch).toBe(files[1].patch);
    expect(sent.reduce((n, f) => n + (f.patch?.length ?? 0), 0)).toBeLessThanOrEqual(100 * 1024);
    // The same files are drawn first, whether the lines are here or not (the server's page and the browser's).
    expect(drawing(sent)).toEqual(drawing(files));
    expect(drawing(sent).first).toBeLessThan(10);
    // Marked Viewed before its lines are here, it still is when they are.
    expect(diffPrint(sent[60])).toBe(diffPrint(files[60]));
    expect(viewedState(markViewed({}, sent[60], true), files[60])).toBe("viewed");
  });
});
