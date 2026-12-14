import { describe, expect, it } from "vitest";
import { editable, newFilePath, saved } from "./file-edit";

const bytes = (s: string) => new TextEncoder().encode(s);

describe("editing a file in the browser", () => {
  it("keeps a file's line endings, and refuses what a text box can't hold", () => {
    const crlf = editable(bytes("a\r\nb\r\n"));
    expect(crlf).toEqual({ text: "a\nb\n", crlf: true });
    expect(saved("a\nb\nc\n", true)).toBe("a\r\nb\r\nc\r\n");
    expect(editable(bytes("a\r\nb\n"))).toEqual({ text: "a\r\nb\n", crlf: false });
    expect("why" in editable(new Uint8Array([1, 0, 2]))).toBe(true);
    expect("why" in editable(new Uint8Array([0xff, 0xfe, 0x41]))).toBe(true);
    expect("why" in editable(new Uint8Array(1_000_001))).toBe(true);
  });

  it("puts a new file under its folder and refuses names that leave it", () => {
    expect(newFilePath("docs", "guide/a.md")).toEqual({ path: "docs/guide/a.md" });
    expect(newFilePath("", "a.md")).toEqual({ path: "a.md" });
    for (const bad of ["", "../x", "a//b", "a/", ".git/config"]) expect("why" in newFilePath("docs", bad)).toBe(true);
  });
});
