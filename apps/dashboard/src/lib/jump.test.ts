import { expect, it } from "vitest";
import { findJumps, jumpTargets, orgJumps } from "./jump";
import type { WorkspaceProject } from "./workspace-api";
import type { ResourceView } from "./workspace-resources";

const project = { id: "prj_1", name: "shop", description: "", icon: null, created_at: 0, resources: [{ kind: "redis", ref: "db_1", x: 0, y: 0, added_at: 0 }] } as WorkspaceProject;
const cache = { kind: "redis", ref: "db_1", name: "shop-cache", href: "/dashboard/redis/db_1" } as ResourceView;

it("⌘K finds a project, its secrets, a resource and a page by the start of any word", () => {
  const targets = jumpTargets([project], new Map([["redis:db_1", cache]]), new Set(["redis"]));
  const hrefs = (q: string) => findJumps(targets, q).map((j) => ("href" in j ? j.href : "action" in j ? `action:${j.action}` : j.id));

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
  const hrefs = (q: string) => findJumps(targets, q).map((j) => ("href" in j ? j.href : "action" in j ? `action:${j.action}` : j.id));

  expect(hrefs("shop").slice(0, 3)).toEqual(["/dashboard/projects/prj_1", "/dashboard/projects/prj_1/secrets", "/dashboard/redis/db_1"]);
  expect(hrefs("shop logs")).toEqual(["/dashboard/projects/prj_1/logs"]);
  expect(hrefs("previews")).toEqual(["/dashboard/previews", "/dashboard/projects/prj_1/previews"]);
  expect(hrefs("settings")).toEqual(["action:agent-settings", "/dashboard/projects/prj_1?settings=general"]);
  expect(hrefs("new")).toEqual(["action:new-project", "/dashboard/access/new", "/dashboard/orgs/new"]);
  expect(hrefs("token")).toEqual(["/dashboard/access/new", "/dashboard/access"]);
  expect(hrefs("sign out")).toEqual(["action:sign-out"]);
});

it("⌘K finds a project's environments by the names last seen, after the project's cards", () => {
  const envs = { prj_1: [{ slug: "development", name: "Development" }, { slug: "staging", name: "Staging" }, { slug: "production", name: "Production" }] };
  const targets = jumpTargets([project], new Map([["redis:db_1", cache]]), new Set(["redis"]), envs);
  const hrefs = (q: string) => findJumps(targets, q).map((j) => ("href" in j ? j.href : "action" in j ? `action:${j.action}` : j.id));

  expect(hrefs("production")).toEqual(["/dashboard/projects/prj_1/secrets?env=production"]);
  expect(hrefs("shop stag")).toEqual(["/dashboard/projects/prj_1/secrets?env=staging"]);
  expect(hrefs("shop").slice(0, 3)).toEqual(["/dashboard/projects/prj_1", "/dashboard/projects/prj_1/secrets", "/dashboard/redis/db_1"]);
  // None seen yet: nothing listed (⌘K fetches nothing to search).
  expect(findJumps(jumpTargets([project], new Map(), new Set()), "production")).toEqual([]);
});

/** A page is found by the words a person would type for it, not only its name: "tokens", "billing",
 *  "passkeys", a project's "flows" and "alerts". A page's name still ranks first. */
it("⌘K finds a page by other words it's known by", () => {
  const targets = jumpTargets([project], new Map([["redis:db_1", cache]]), new Set(["redis"]));
  const hrefs = (q: string) => findJumps(targets, q).map((j) => ("href" in j ? j.href : "action" in j ? `action:${j.action}` : j.id));

  expect(hrefs("tokens")).toEqual(["/dashboard/access"]);
  expect(hrefs("billing")).toEqual(["/dashboard/settings/billing"]);
  expect(hrefs("passkeys")).toEqual(["/dashboard/account"]);
  expect(hrefs("invite")).toEqual(["/dashboard/invites", "/dashboard/people", "/dashboard/projects/prj_1/members"]);
  expect(hrefs("shop flows")).toEqual(["/dashboard/projects/prj_1/previews"]);
  expect(hrefs("alerts")).toEqual(["/dashboard/projects/prj_1?settings=services"]);
  expect(hrefs("organisation")).toEqual(["/dashboard/orgs/new"]);
});

/** ⌘K reaches an organisation (Linear's Switch workspace): its page, settings, members and billing
 *  by name, a switch to it, and back to your own from inside it. */
it("finds an organisation's places and switches context", () => {
  const orgs = [{ id: "org_1", name: "acme", display_name: "Acme" }];
  const mine = orgJumps(orgs, "personal");
  expect(findJumps(mine, "acme").map((j) => j.label)).toEqual(["Acme", "Acme settings", "Acme members", "Acme billing", "Switch to Acme"]);
  expect(findJumps(mine, "switch")[0]).toMatchObject({ scope: "org_1" });
  const inside = orgJumps(orgs, "org_1");
  expect(inside.some((j) => j.label === "Switch to Acme")).toBe(false);
  expect(findJumps(inside, "switch")[0]).toMatchObject({ label: "Switch to your own", scope: "personal" });
});
