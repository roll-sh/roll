import { readFileSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import type { Preview } from "./previews-api";
import { verdict } from "./preview-verdict";

// The cases the pull request comment's writer checks too (code-control's `github/verdict.rs`).
const fixture = JSON.parse(readFileSync(join(__dirname, "..", "..", "..", "..", "crates", "code-control", "tests", "fixtures", "preview-verdict.json"), "utf8")) as {
  base: object;
  cases: { name: string; preview: object; verdict: { target: string; text: string; tone: string }[] }[];
};
const preview = (name: string) => ({ ...fixture.base, ...fixture.cases.find((c) => c.name === name)!.preview }) as unknown as Preview;

describe("verdict", () => {
  it("leads with what breaks, then what waits on someone, then what's worth a look; nothing when nothing's new", () => {
    for (const c of fixture.cases) expect(verdict(preview(c.name)), c.name).toEqual(c.verdict);
    // roll's reviewer's read leads, only for this head.
    const p = preview("every rule at once");
    const read = { head: "h", explained: [{ page: "/", why: "a" }], unexplained: [{ page: "/p", why: "b" }], unjudged: [] };
    expect(verdict(p, read)[0]).toEqual({ target: "visual", text: "roll's reviewer: the diff explains 1 of 2 changed pages; 1 it doesn't", tone: "attention" });
    expect(verdict({ ...p, head: "older" }, read)[0].target).toBe("secrets");
  });
});
