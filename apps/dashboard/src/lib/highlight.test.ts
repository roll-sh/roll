import { describe, expect, it } from "vitest";
import { HIGHLIGHT_MAX_BYTES, highlight, highlightFile } from "./highlight";

describe("highlight", () => {
  it("skips unknown languages and huge files", async () => {
    expect(await highlight("x", null)).toBeNull();
    expect(await highlight("x".repeat(HIGHLIGHT_MAX_BYTES + 1), "typescript")).toBeNull();
    expect(await highlight("x", "not-a-language")).toBeNull();
  });

  it("says what each word is, and outlines what the file defines (not what it calls)", async () => {
    const code = ["export interface Foo { a: string }", "const LIMIT = 10;", "export function run(n: number) {", '  const local = helper(n, "x");', "  return local;", "}", "class A {", "  go() {}", "}"].join("\n");
    // The grammar's first use compiles it, and a line shiki can't finish in its time limit comes
    // back plain: under load, line 2 lost its constant. Read once to warm it, then for real.
    await highlightFile(code, "typescript");
    const lit = await highlightFile(code, "typescript");
    const classes = new Map(lit!.tokens.flat().map((t) => [t.t, t.c]));
    expect(classes.get("export")).toBe("sh-keyword");
    expect(classes.get("Foo")).toBe("sh-type");
    expect(classes.get("10")).toBe("sh-number");
    expect(classes.get('"x"')).toBe("sh-string");
    expect(classes.get("helper")).toBe("sh-function");
    expect(lit!.outline).toEqual([
      { kind: "type", name: "Foo", line: 1, depth: 0 },
      { kind: "constant", name: "LIMIT", line: 2, depth: 0 },
      { kind: "function", name: "run", line: 3, depth: 0 },
      { kind: "type", name: "A", line: 7, depth: 0 },
      { kind: "method", name: "go", line: 8, depth: 1 },
    ]);
  });

  it("outlines a document by its headings, each at its level", async () => {
    const lit = await highlightFile("# Title\n\ntext\n\n## Install now\n\n### Deep\n", "markdown");
    expect(lit!.outline).toEqual([
      { kind: "heading", name: "Title", line: 1, depth: 0 },
      { kind: "heading", name: "Install now", line: 5, depth: 1 },
      { kind: "heading", name: "Deep", line: 7, depth: 2 },
    ]);
  });
});
