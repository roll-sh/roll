import { describe, expect, it } from "vitest";
import { editable, indentUnit, newFilePath, saved, tabEdit, uploadProblem } from "./file-edit";

const bytes = (s: string) => new TextEncoder().encode(s);

describe("editing a file in the browser", () => {
  it("keeps a file's line endings, and refuses what a text box can't hold", () => {
    const crlf = editable(bytes("a\r\nb\r\n"));
    expect(crlf).toEqual({ text: "a\nb\n", crlf: true, bom: false, mixed: false });
    expect(saved("a\nb\nc\n", { crlf: true, bom: false })).toBe("a\r\nb\r\nc\r\n");
    // Mixed endings can't survive a text box: said, and saved with `\n`.
    expect(editable(bytes("a\r\nb\n"))).toEqual({ text: "a\nb\n", crlf: false, bom: false, mixed: true });
    // A byte order mark goes back as it came.
    const bom = editable(new Uint8Array([0xef, 0xbb, 0xbf, 0x61, 0x0a]));
    expect(bom).toEqual({ text: "a\n", crlf: false, bom: true, mixed: false });
    expect(saved("a\n", { crlf: false, bom: true })).toBe("\ufeffa\n");
    expect("why" in editable(new Uint8Array([1, 0, 2]))).toBe(true);
    expect("why" in editable(new Uint8Array([0xff, 0xfe, 0x41]))).toBe(true);
    expect("why" in editable(new Uint8Array(1_000_001))).toBe(true);
  });

  it("indents with the file's own unit, line by line, and outdents", () => {
    expect(indentUnit("a:\n    b\n", "x.py")).toBe("    ");
    expect(indentUnit("a:\n  b\n    c\n", "x.yaml")).toBe("  ");
    expect(indentUnit("", "new.yaml")).toBe("  ");
    expect(indentUnit("", "Makefile")).toBe("\t");
    expect(tabEdit("ab", 1, 1, "  ", false)).toEqual({ from: 1, to: 1, insert: "  ", select: [3, 3] });
    // Three selected lines are indented, not replaced; the line the selection ends at the start of isn't.
    const text = "one\ntwo\nthree\nfour";
    const e = tabEdit(text, 1, text.indexOf("four"), "  ", false);
    expect(text.slice(0, e.from) + e.insert + text.slice(e.to)).toBe("  one\n  two\n  three\nfour");
    const back = tabEdit("  one\n\ttwo\n three", 0, 18, "  ", true);
    expect(back.insert).toBe("one\ntwo\nthree");
    // Shift+Tab with the caret inside a line's indent: the caret stays a caret on that line.
    expect(tabEdit("  x", 0, 0, "  ", true).select).toEqual([0, 0]);
    expect(tabEdit("a\n  x\n  y", 2, 2, "  ", true).select).toEqual([2, 2]);
    // A selection ending inside the last line's indent keeps its start and ends on that line.
    expect(tabEdit("a\n    b", 0, 3, "    ", true).select).toEqual([0, 2]);
    // A file starting with a newline: its first line is the empty one.
    expect(tabEdit("\n\nx", 0, 1, "  ", false)).toMatchObject({ from: 0 });
    // A tab unit outdents a space-indented line by up to four.
    expect(tabEdit("      x", 0, 7, "\t", true).insert).toBe("  x");
  });

  it("refuses an upload a folder or link here has the name of", () => {
    expect(uploadProblem([{ name: "src", size: 1 }], [{ name: "src", kind: "dir" }])).toMatch(/folder or link called src/);
    expect(uploadProblem([{ name: "a.txt", size: 1 }], [{ name: "a.txt", kind: "file" }])).toBeNull();
  });

  it("puts a new file under its folder and refuses names that leave it", () => {
    expect(newFilePath("docs", "guide/a.md")).toEqual({ path: "docs/guide/a.md" });
    expect(newFilePath("", "a.md")).toEqual({ path: "a.md" });
    for (const bad of ["", "../x", "a//b", "a/", ".git/config"]) expect("why" in newFilePath("docs", bad)).toBe(true);
  });
});
