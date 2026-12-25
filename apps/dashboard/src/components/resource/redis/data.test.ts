import { describe, expect, it } from "vitest";
import type { ProjectCan } from "@/lib/workspace-api";
import { canOf, type Can } from "../page";
import { familyOf, rightsOf, type Db } from "./data";

const db = (id: string, parent_id: string | null = null, more: Partial<Db> = {}) => ({ id, name: id, parent_id, created_at: 1, protected: false, ...more }) as Db;

describe("a card's database and its branches", () => {
  it("has the branches of its branches, and nobody else's", () => {
    const all = [db("other"), db("cache"), db("a", "cache"), db("b", "a"), db("c", "other")];
    expect(familyOf(all, "cache").map((d) => d.id)).toEqual(["cache", "a", "b"]);
    expect(familyOf(all, "a").map((d) => d.id)).toEqual(["a", "b"]);
    expect(familyOf(all, "gone")).toEqual([]);
  });
  it("lets a developer open and change only the branches that aren't protected", () => {
    const looks = { protected: true, can: ["read" as const], ask: [] };
    const works = { protected: false, can: ["read" as const, "write" as const, "reveal" as const], ask: [] };
    const said: ProjectCan = { project: { can: ["read"], ask: [], arrange: true, create: [] }, resources: { "redis:cache": { ...looks, environments: { open: works, protected: looks } } }, until: null, next: null };
    const may = (can: Can, mark: boolean) => { const r = rightsOf(can, db("a", "cache", { protected: mark })); return [r.contents, r.change, r.manage]; };
    const developer = canOf("redis", "developer", said, "redis:cache");
    expect([may(developer, true), may(developer, false)]).toEqual([[false, false, false], [true, true, false]]);
    expect(may(canOf("redis", "developer"), false)).toEqual([false, false, false]);
    expect(may(canOf("redis", "admin"), true)).toEqual([true, true, true]);
  });
});
