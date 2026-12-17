import { describe, expect, it } from "vitest";
import { carryDrafts, carryLines, type Read, type RevisionAt } from "./draft-carry";
import { emptyPending, reviewPayload, type DraftComment } from "./review";

const lines = (n: number[]) => n.map((i) => `line ${i}`).join("\n") + "\n";
const range = (a: number, b: number) => Array.from({ length: b - a + 1 }, (_, i) => a + i);

describe("carrying a pending review to a new revision", () => {
  it("moves lines that are unchanged and together, and no others", () => {
    const old = lines([1, 2, 3, 4, 5]);
    const now = `new top\n${lines([1, 2, 3])}changed 4\nline 5\n`;
    expect(carryLines(old, now, 2, 3)).toEqual([3, 4]);
    expect(carryLines(old, now, 4, 4)).toBeNull();
    expect(carryLines(old, now, 3, 5)).toBeNull();
    expect(carryLines(old, old, 9, 9)).toEqual([9, 9]);
    // A long file edited near both ends: what's between them moves, whatever the distance.
    const long = lines(range(1, 3000));
    const edited = long.replace("line 10\n", "line ten\n").replace("line 2990\n", "line 2990 changed\n");
    expect(carryLines(long, edited, 1500, 1502)).toEqual([1500, 1502]);
    // Lines that appear twice go where the nearest unique line above them went.
    expect(carryLines("a\nx\nb\nx\n", "new\na\nx\nb\nx\n", 4, 4)).toEqual([5, 5]);
  });

  const files: Record<string, string> = {
    "h1:a.txt": lines([1, 2, 3]),
    "h2:a.txt": `top\n${lines([1])}two\nline 3\n`,
    "h1:b.txt": "x\n",
    "b1:a.txt": lines([1, 2]),
    "b2:a.txt": `merged\n${lines([1, 2])}`,
  };
  const at: RevisionAt = (n) => ({ 1: { head: "h1", base: "b1" }, 2: { head: "h2", base: "b2" } })[n] ?? null;
  const read: Read = async (rev, path) => files[`${rev}:${path}`] ?? null;
  const c = (over: Partial<DraftComment>): DraftComment => ({ id: over.id ?? "d", path: "a.txt", line: 1, body: "b", ...over });

  it("moves each comment from its own revision, marks the rest outdated, and never sends an outdated one", async () => {
    const p = {
      ...emptyPending("chg", 1),
      comments: [
        c({ id: "kept", line: 1 }),
        c({ id: "gone", line: 2 }),
        c({ id: "old", side: "old", line: 2 }),
        c({ id: "file", line: 0, subject: "file" }),
        c({ id: "deleted", path: "b.txt", line: 1 }),
        // Written on revision 2 already (only the summary was older): its lines are 2's.
        c({ id: "new", line: 1, revision: 2 }),
      ],
    };
    const { pending: next, done } = await carryDrafts(p, 2, at, read);
    const by = Object.fromEntries(next.comments.map((d) => [d.id, d]));
    expect([done, next.revision]).toEqual([true, 2]);
    expect(by.kept).toMatchObject({ line: 2, revision: 2 });
    expect(by.gone.outdated).toBe(true);
    // The old side moved with the base (a merge of the default branch).
    expect(by.old).toMatchObject({ line: 3, revision: 2 });
    expect(by.file.outdated).toBeUndefined();
    expect(by.deleted.outdated).toBe(true);
    expect(by.new).toEqual(p.comments[5]);
    expect(reviewPayload(next, "comment").comments?.map((x) => [x.line, "revision" in x])).toEqual([[2, false], [3, false], [0, false], [1, false]]);
  });

  it("leaves a comment whose revision it can't read for later, and stops at a failed read", async () => {
    const p = { ...emptyPending("chg", 1), comments: [c({ id: "far", revision: 0 })] };
    expect((await carryDrafts(p, 2, at, read)).done).toBe(false);
    const failing: Read = async () => {
      throw new Error("502");
    };
    await expect(carryDrafts({ ...emptyPending("chg", 1), comments: [c({})] }, 2, at, failing)).rejects.toThrow("502");
  });
});
