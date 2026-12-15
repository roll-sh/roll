import { describe, expect, it } from "vitest";
import { diffLines, expandAll, expandSome, hideWhitespace, parsePatch, splitRows, toPatch } from "./diff";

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

describe("expandSome", () => {
  // New: n1…n60, line 30 changed from o30.
  const text = Array.from({ length: 60 }, (_, i) => `n${i + 1}`).join("\n") + "\n";
  const lines = parsePatch("@@ -27,7 +27,7 @@\n n27\n n28\n n29\n-o30\n+n30\n n31\n n32\n n33\n");
  const show = (ls: ReturnType<typeof expandSome>) => ls.map((l) => (l.gap ? `gap ${l.gap.index} ${l.gap.at} ${l.gap.hidden}` : `${l.old}:${l.new}`));

  it("marks each hunk's gap from the patch alone; the one after the last hunk needs the file", () => {
    expect(show(expandSome(lines, null)).slice(0, 2)).toEqual(["gap 0 start 26", "27:27"]);
    // After the last hunk, before the file's read: a row, how many unknown (none for an added file).
    expect(show(expandSome(lines, null)).at(-1)).toBe("gap 1 end null");
    expect(expandSome(parsePatch("@@ -0,0 +1,2 @@\n+a\n+b\n"), null).some((l) => l.gap?.at === "end")).toBe(false);
    expect(show(expandSome(lines, text)).at(-1)).toBe("gap 1 end 27");
  });

  it("shows a gap's lines from either end, and drops its row once it's all shown", () => {
    const some = show(expandSome(lines, text, { 0: { top: 0, bottom: 20 }, 1: { top: 20, bottom: 0 } }));
    expect(some.slice(0, 3)).toEqual(["gap 0 start 6", "7:7", "8:8"]);
    expect(some.slice(-2)).toEqual(["53:53", "gap 1 end 7"]);
    const whole = show(expandSome(lines, text, { 0: { top: 26, bottom: 0 }, 1: { top: 0, bottom: 99 } }));
    expect(whole.filter((l) => l.startsWith("gap"))).toEqual([]);
    expect(whole).toHaveLength(61);
  });
});

describe("diffLines on a long file", () => {
  it("compares only what's between the lines both share (a one-line edit of 3,000 lines)", () => {
    const a = Array.from({ length: 3000 }, (_, i) => `l${i + 1}`).join("\n");
    const rows = diffLines(a, a.replace("l1500\n", "L1500\n"));
    expect(rows.filter((r) => r.kind !== "ctx").map((r) => [r.kind, r.old, r.new, r.text])).toEqual([
      ["del", 1500, null, "l1500"],
      ["add", null, 1500, "L1500"],
    ]);
    expect(rows.at(-1)).toMatchObject({ kind: "ctx", old: 3000, new: 3000 });
  });
});

describe("toPatch", () => {
  it("makes an edit's rows a patch a diff view reads back the same", () => {
    const a = Array.from({ length: 20 }, (_, i) => `l${i + 1}`).join("\n");
    const b = a.replace("l2\n", "L2\n").replace("l18", "l18\nnew");
    const { patch, additions, deletions } = toPatch(diffLines(a, b));
    expect([additions, deletions]).toEqual([2, 1]);
    // Two hunks: the changes are more than twice the context apart.
    expect(patch.split("\n").filter((l) => l.startsWith("@@"))).toEqual(["@@ -1,5 +1,5 @@", "@@ -16,5 +16,6 @@"]);
    const back = parsePatch(patch).filter((l) => l.kind !== "hunk");
    expect(back.find((l) => l.kind === "add" && l.text === "new")).toMatchObject({ new: 19 });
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
