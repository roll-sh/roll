import { describe, expect, it } from "vitest";
import { carryDrafts, carryLines } from "./draft-carry";
import { emptyPending, reviewPayload, type DraftComment } from "./review";

const lines = (n: number[]) => n.map((i) => `line ${i}`).join("\n") + "\n";

describe("carrying a pending review to a new revision", () => {
  it("moves lines that are unchanged and together, and no others", () => {
    const old = lines([1, 2, 3, 4, 5]);
    const now = `new top\n${lines([1, 2, 3])}changed 4\nline 5\n`;
    expect(carryLines(old, now, 2, 3)).toEqual([3, 4]);
    expect(carryLines(old, now, 4, 4)).toBeNull();
    expect(carryLines(old, now, 3, 5)).toBeNull();
    expect(carryLines(old, old, 9, 9)).toEqual([9, 9]);
  });

  it("moves each new-side comment, marks the rest outdated, and never sends an outdated one", async () => {
    const files: Record<string, string> = {
      "old:a.txt": lines([1, 2, 3]),
      "new:a.txt": `top\n${lines([1])}two\nline 3\n`,
      "old:b.txt": "x\n",
    };
    const c = (over: Partial<DraftComment>): DraftComment => ({ id: over.id ?? "d", path: "a.txt", line: 1, body: "b", ...over });
    const p = {
      ...emptyPending("chg", 1),
      comments: [c({ id: "kept", line: 1 }), c({ id: "gone", line: 2 }), c({ id: "old", side: "old", line: 2 }), c({ id: "file", line: 0, subject: "file" }), c({ id: "deleted", path: "b.txt", line: 1 })],
    };
    const next = await carryDrafts(p, 2, "old", "new", async (rev, path) => files[`${rev}:${path}`] ?? null);
    const by = Object.fromEntries(next.comments.map((d) => [d.id, d]));
    expect(next.revision).toBe(2);
    expect(by.kept).toMatchObject({ line: 2 });
    expect(by.kept.outdated).toBeUndefined();
    expect(by.gone.outdated).toBe(true);
    expect(by.old).toEqual(p.comments[2]);
    expect(by.file.outdated).toBeUndefined();
    expect(by.deleted.outdated).toBe(true);
    expect(reviewPayload(next, "comment").comments?.map((x) => x.line)).toEqual([2, 2, 0]);
  });
});
