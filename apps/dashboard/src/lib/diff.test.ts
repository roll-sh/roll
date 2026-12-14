import { describe, expect, it } from "vitest";
import { diffLines, expandAll, hideWhitespace, parsePatch, splitRows } from "./diff";

const patch = [
  "diff --git a/x b/x",
  "index 1..2 100644",
  "--- a/x",
  "+++ b/x",
  "@@ -1,4 +1,4 @@ fn main",
  " one",
  "-two",
  "+TWO",
  "+extra",
  " three",
  "\\ No newline at end of file",
  "@@ -10,2 +11,1 @@",
  "-gone",
  " kept",
  "",
].join("\n");

describe("parsePatch", () => {
  it("numbers old and new lines and drops file headers", () => {
    const rows = parsePatch(patch);
    expect(rows.map((r) => [r.kind, r.old, r.new, r.text])).toEqual([
      ["hunk", null, null, "@@ -1,4 +1,4 @@ fn main"],
      ["ctx", 1, 1, "one"],
      ["del", 2, null, "two"],
      ["add", null, 2, "TWO"],
      ["add", null, 3, "extra"],
      ["ctx", 3, 4, "three"],
      ["note", null, null, "\\ No newline at end of file"],
      ["hunk", null, null, "@@ -10,2 +11,1 @@"],
      ["del", 10, null, "gone"],
      ["ctx", 11, 11, "kept"],
    ]);
  });

  it("keeps lines that start like file headers inside a hunk", () => {
    const rows = parsePatch(["--- a/x", "+++ b/x", "@@ -1,2 +1,2 @@", "--- old rule", "+++ new rule", " ok"].join("\n"));
    expect(rows.map((r) => [r.kind, r.text])).toEqual([
      ["hunk", "@@ -1,2 +1,2 @@"],
      ["del", "-- old rule"],
      ["add", "++ new rule"],
      ["ctx", "ok"],
    ]);
  });

  it("handles an empty patch", () => {
    expect(parsePatch("")).toEqual([]);
  });
});

describe("splitRows", () => {
  it("pairs deletions with the additions after them", () => {
    const rows = splitRows(parsePatch(patch));
    const pair = rows.map(([l, r]) => [l?.text ?? null, r?.text ?? null]);
    expect(pair.slice(1, 5)).toEqual([
      ["one", "one"],
      ["two", "TWO"],
      [null, "extra"],
      ["three", "three"],
    ]);
    expect(pair).toContainEqual(["gone", null]);
  });
});

describe("diffLines", () => {
  it("keeps common lines and pairs a changed one for the split view", () => {
    const rows = diffLines("A=1\nB=2\nC=3", "A=1\nB=20\nC=3\nD=4");
    expect(rows.map((r) => [r.kind, r.text])).toEqual([["ctx", "A=1"], ["del", "B=2"], ["add", "B=20"], ["ctx", "C=3"], ["add", "D=4"]]);
    expect(splitRows(rows)[1].map((s) => s?.text)).toEqual(["B=2", "B=20"]);
  });
});

describe("expandAll", () => {
  it("fills every gap between hunks from the new file, numbered on both sides", () => {
    // Old: a b c d e f g h; new: a b C d e f g h i (c changed, i added at the end).
    const patch = "@@ -2,3 +2,3 @@\n b\n-c\n+C\n d\n@@ -7,2 +7,3 @@\n g\n h\n+i\n";
    const full = expandAll(parsePatch(patch), "a\nb\nC\nd\ne\nf\ng\nh\ni\n");
    expect(full.map((l) => `${l.kind}:${l.old ?? "-"}:${l.new ?? "-"}:${l.text}`)).toEqual([
      "ctx:1:1:a",
      "ctx:2:2:b",
      "del:3:-:c",
      "add:-:3:C",
      "ctx:4:4:d",
      "ctx:5:5:e",
      "ctx:6:6:f",
      "ctx:7:7:g",
      "ctx:8:8:h",
      "add:-:9:i",
    ]);
  });
});

describe("hideWhitespace", () => {
  it("reads lines that differ only in whitespace as unchanged, and keeps real changes", () => {
    const patch = "@@ -1,3 +1,3 @@\n-if (a) {\n-  run();\n-}\n+if (a)  {\n+    run(b);\n+}\n";
    const quiet = hideWhitespace(parsePatch(patch));
    expect(quiet.map((l) => `${l.kind}:${l.old ?? "-"}:${l.new ?? "-"}:${l.text}`)).toEqual([
      "hunk:-:-:@@ -1,3 +1,3 @@",
      "ctx:1:1:if (a)  {",
      "del:2:-:  run();",
      "add:-:2:    run(b);",
      "ctx:3:3:}",
    ]);
  });
});
