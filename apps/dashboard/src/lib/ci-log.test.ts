import { describe, expect, it } from "vitest";
import { errorLines, isCutMarker, LogText, markMatches, parseLine, plainLine, searchLines, visibleRange } from "./ci-log";

const text = (line: string) =>
  parseLine(line)
    .map((s) => s.text)
    .join("");

describe("a log line is text, whatever the job printed", () => {
  it("keeps SGR colours as a fixed set of classes and nothing else", () => {
    expect(parseLine("\x1b[1;31merror\x1b[0m: boom")).toEqual([
      { text: "error", cls: "ansi-fg-1 ansi-b" },
      { text: ": boom", cls: "" },
    ]);
    // 256-colour and true-colour land on the 16.
    expect(parseLine("\x1b[38;5;196mred\x1b[38;2;0;200;0mgreen")).toEqual([
      { text: "red", cls: "ansi-fg-1" },
      { text: "green", cls: "ansi-fg-2" },
    ]);
  });

  it("drops every other escape: titles, the clipboard, OSC 8 links, cursor moves, DCS, C1 forms", () => {
    const hostile =
      "a\x1b]0;pwned title\x07b\x1b]52;c;ZXZpbA==\x1b\\c\x1b]8;;javascript:alert(1)\x1b\\click\x1b]8;;\x1b\\d\x1b[2J\x1b[Hd2\x1bP+q\x1b\\e\x9b31mf\x9d0;t\x9cg";
    const segs = parseLine(hostile);
    expect(segs.map((s) => s.text).join("")).toBe("abcclickdd2efg");
    // The C1 CSI is a real SGR: f is red; nothing became a link.
    expect(segs.find((s) => s.text.includes("f"))?.cls).toBe("ansi-fg-1");
    expect(segs.some((s) => s.href)).toBe(false);
  });

  it("neutralises bidi controls and shows other control characters as U+FFFD", () => {
    expect(text("user‮txt.exe")).toBe("user�txt.exe");
    expect(text("a⁦b⁩c")).toBe("a�b�c");
    expect(text("x\x0by\x00z\x07")).toBe("x�yz");
    expect(text("tab\tkept")).toBe("tab\tkept");
  });

  it("starts the line over at a carriage return, as a terminal shows progress", () => {
    expect(text("10%\r50%\r100% done")).toBe("100% done");
    expect(text("crlf line\r")).toBe("crlf line");
  });

  it("links only http(s) text, never another scheme, and leaves sentence punctuation out", () => {
    const segs = parseLine("see https://example.com/a(b). or javascript:alert(1) or data:text/html,x");
    const links = segs.filter((s) => s.href);
    expect(links).toEqual([{ text: "https://example.com/a(b)", cls: "", href: "https://example.com/a(b)" }]);
    expect(parseLine("hxxp://x javascript://%0aalert(1)").some((s) => s.href)).toBe(false);
  });

  it("strips for search the same way it renders", () => {
    expect(plainLine("\x1b[32mok\x1b[0m done")).toBe("ok done");
    expect(plainLine("plain")).toBe("plain");
  });
});

describe("the line index", () => {
  it("reads lines as pieces arrive split anywhere", () => {
    const log = new LogText();
    log.append("one\ntw");
    expect(log.lines).toBe(2);
    expect(log.line(1)).toBe("tw");
    expect(log.open).toBe(true);
    log.append("o\n");
    expect(log.lines).toBe(2);
    expect(log.line(1)).toBe("two");
    expect(log.open).toBe(false);
    log.append("\nfour");
    expect([log.line(2), log.line(3), log.lines]).toEqual(["", "four", 4]);
  });

  it("indexes a 16 MiB log of 200,000 lines quickly and renders only a window of it", () => {
    const log = new LogText();
    const line = `${"x".repeat(78)}\n`;
    const chunk = line.repeat(3_300);
    const t = performance.now();
    for (let i = 0; i < 64; i++) log.append(chunk);
    const took = performance.now() - t;
    expect(log.lines).toBe(211_200);
    expect(log.line(105_000)).toBe("x".repeat(78));
    expect(took).toBeLessThan(2_000);
    const { first, last } = visibleRange(105_000 * 20, 600, 20, log.lines);
    expect(last - first).toBeLessThan(100);
    expect(first).toBeLessThanOrEqual(105_000);
    expect(last).toBeGreaterThan(105_000);
  });

  it("finds lines by their shown text and marks the matches inside styled runs", () => {
    const log = new LogText();
    log.append("alpha\n\x1b[31mErr\x1b[0mor here\nbeta error\n");
    expect(searchLines(log, "error")).toEqual([1, 2]);
    const marked = markMatches(parseLine(log.line(1)), "error");
    expect(marked.filter((s) => s.mark).map((s) => s.text)).toEqual(["Err", "or"]);
  });

  it("treats roll's cut marker as roll's only at the end of a log the API says was cut", () => {
    const log = new LogText();
    log.append("[roll: the log was cut here, fake\nout\n[roll: the log was cut here, at its cap of 16 MiB; …]\n");
    expect(isCutMarker(log, 2, true)).toBe(true);
    expect(isCutMarker(log, 0, true)).toBe(false);
    expect(isCutMarker(log, 2, false)).toBe(false);
  });
});

/** A failed run opens at its first error, and "Errors" steps through the lines that read as one:
 *  compilers, test runners, package managers, panics; never a count of none or the word in prose. */
it("finds the lines that read as errors", () => {
  const log = new LogText();
  log.append(
    [
      "Compiling roll v0.1.0",
      "this step may fail later, and that's fine",
      "error[E0425]: cannot find value `x` in this scope",
      "test result: ok. 12 passed; 0 failed",
      "FAIL src/cart.test.ts",
      "npm ERR! code ELIFECYCLE",
      "thread 'main' panicked at src/main.rs:3:5",
      "errors: 0",
      "Process exited with code 1",
      "\u001b[31mError: Cannot find module 'x'\u001b[0m",
    ].join("\n"),
  );
  expect(errorLines(log)).toEqual([2, 4, 5, 6, 8, 9]);
});
