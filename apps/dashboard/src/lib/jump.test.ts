import { expect, it } from "vitest";
import { findJumps, jumpTargets } from "./jump";
import type { WorkspaceProject } from "./workspace-api";
import type { ResourceView } from "./workspace-resources";

const project = { id: "prj_1", name: "shop", description: "", icon: null, created_at: 0, resources: [{ kind: "redis", ref: "db_1", x: 0, y: 0, added_at: 0 }] } as WorkspaceProject;
const cache = { kind: "redis", ref: "db_1", name: "shop-cache", href: "/dashboard/redis/db_1" } as ResourceView;

it("⌘K finds a project, its secrets, a resource and a page by the start of any word", () => {
  const targets = jumpTargets([project], new Map([["redis:db_1", cache]]), new Set(["redis"]));
  const hrefs = (q: string) => findJumps(targets, q).map((j) => ("href" in j ? j.href : `action:${j.action}`));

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

it("⌘K finds a project's own pages and the shell's actions, and a project's name still shows its cards first", () => {
  const targets = jumpTargets([project], new Map([["redis:db_1", cache]]), new Set(["redis"]));
  const hrefs = (q: string) => findJumps(targets, q).map((j) => ("href" in j ? j.href : `action:${j.action}`));

  expect(hrefs("shop").slice(0, 3)).toEqual(["/dashboard/projects/prj_1", "/dashboard/projects/prj_1/secrets", "/dashboard/redis/db_1"]);
  expect(hrefs("shop logs")).toEqual(["/dashboard/projects/prj_1/logs"]);
  expect(hrefs("previews")).toEqual(["/dashboard/projects/prj_1/previews"]);
  expect(hrefs("settings")).toEqual(["action:agent-settings", "/dashboard/projects/prj_1?settings=general"]);
  expect(hrefs("new")).toEqual(["action:new-project", "/dashboard/access/new"]);
  expect(hrefs("token")).toEqual(["/dashboard/access/new"]);
  expect(hrefs("sign out")).toEqual(["action:sign-out"]);
});

it("⌘K finds a project's environments by the names last seen, after the project's cards", () => {
  const envs = { prj_1: [{ slug: "development", name: "Development" }, { slug: "staging", name: "Staging" }, { slug: "production", name: "Production" }] };
  const targets = jumpTargets([project], new Map([["redis:db_1", cache]]), new Set(["redis"]), envs);
  const hrefs = (q: string) => findJumps(targets, q).map((j) => ("href" in j ? j.href : `action:${j.action}`));

  expect(hrefs("production")).toEqual(["/dashboard/projects/prj_1/secrets?env=production"]);
  expect(hrefs("shop stag")).toEqual(["/dashboard/projects/prj_1/secrets?env=staging"]);
  expect(hrefs("shop").slice(0, 3)).toEqual(["/dashboard/projects/prj_1", "/dashboard/projects/prj_1/secrets", "/dashboard/redis/db_1"]);
  // None seen yet: nothing listed (⌘K fetches nothing to search).
  expect(findJumps(jumpTargets([project], new Map(), new Set()), "production")).toEqual([]);
});
