import { expect, it } from "vitest";
import { findJumps, jumpTargets } from "./jump";
import type { WorkspaceProject } from "./workspace-api";
import type { ResourceView } from "./workspace-resources";

const project = { id: "prj_1", name: "shop", description: "", icon: null, created_at: 0, resources: [{ kind: "redis", ref: "db_1", x: 0, y: 0, added_at: 0 }] } as WorkspaceProject;
const cache = { kind: "redis", ref: "db_1", name: "shop-cache", href: "/dashboard/redis/db_1" } as ResourceView;

it("⌘K finds a project, its secrets, a resource and a page by the start of any word", () => {
  const targets = jumpTargets([project], new Map([["redis:db_1", cache]]), new Set(["redis"]));
  const hrefs = (q: string) => findJumps(targets, q).map((j) => j.href);

  expect(hrefs("shop")[0]).toBe("/dashboard/projects/prj_1");
  expect(hrefs("shop sec")).toEqual(["/dashboard/projects/prj_1/secrets"]);
  expect(hrefs("cache")).toEqual(["/dashboard/redis/db_1"]);
  expect(findJumps(targets, "cache")[0].hint).toBe("Redis · shop");
  expect(hrefs("redis")).toContain("/dashboard/redis");
  // Only the products this rolld runs: no Streams page without streams.
  expect(hrefs("streams")).toEqual([]);
  // Words start where they start: "ache" isn't "cache".
  expect(hrefs("ache")).toEqual([]);
});
