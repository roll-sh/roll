import { expect, it } from "vitest";
import { findJumps, jumpTargets, orgJumps } from "./jump";
import type { WorkspaceProject } from "./workspace-api";
import type { ResourceView } from "./workspace-resources";

const project = { id: "prj_1", name: "shop", description: "", icon: null, created_at: 0, resources: [{ kind: "redis", ref: "db_1", x: 0, y: 0, added_at: 0 }] } as WorkspaceProject;
const card = "/dashboard/projects/prj_1?card=redis:db_1";
const secrets = "/dashboard/projects/prj_1?card=secrets";
const cache = { kind: "redis", ref: "db_1", name: "shop-cache", href: "/dashboard/redis/db_1" } as ResourceView;

it("⌘K finds a project, its secrets, a resource and a page by the start of any word", () => {
  const targets = jumpTargets([project], new Map([["redis:db_1", cache]]), new Set(["redis"]));
  const hrefs = (q: string) => findJumps(targets, q).map((j) => ("href" in j ? j.href : "action" in j ? `action:${j.action}` : j.id));

  expect(hrefs("shop")[0]).toBe("/dashboard/projects/prj_1");
  expect(hrefs("shop sec")).toEqual([secrets]);
  expect(hrefs("cache")[0]).toBe(card);
  expect(hrefs("cache settings")).toEqual([`${card}&place=settings`]);
  expect(findJumps(targets, "cache")[0].hint).toBe("Redis · shop");
  // Only the products this rolld runs: no Streams page without streams.
  expect(hrefs("streams")).toEqual([]);
  // All of storage is only for whoever runs this roll: nobody is led to a page that turns them away.
  const storage = (runs: boolean) => findJumps(jumpTargets([], new Map(), new Set(["bucket"]), {}, true, runs), "all of storage").length;
  expect([storage(false), storage(true)]).toEqual([0, 1]);
  // Words start where they start: "ache" isn't "cache".
  expect(hrefs("ache")).toEqual([]);
});

it("⌘K has a row for all of a kind that has no page for them, and only for more than one", () => {
  const all = (...names: string[]) => findJumps(jumpTargets([], new Map(names.map((n) => [`redis:${n}`, { ...cache, ref: n, name: n }])), new Set(["redis"])), "redis").find((j) => "kind" in j && j.id === "kind:redis");
  expect(all("a", "b")).toMatchObject({ label: "Redis", hint: "All 2", kind: "redis" });
  expect(all("a")).toBeUndefined();
  // The only one there is opens by its kind's words.
  const db = { kind: "postgres", ref: "prj_9", name: "orders" } as ResourceView;
  expect(findJumps(jumpTargets([], new Map([["postgres:prj_9", db]]), new Set(["postgres"])), "databases").map((j) => j.label)).toEqual(["orders"]);
});

/** The same project with an app in it, on a rolld that runs them. */
const withApp = { ...project, resources: [...project.resources, { kind: "service", ref: "svc_1", x: 0, y: 0, added_at: 0 }] } as WorkspaceProject;
const everything = new Set<ResourceView["kind"]>(["redis", "repo", "service"]);

it("⌘K finds a project's own pages and the shell's actions, and a project's name still shows its cards first", () => {
  const targets = jumpTargets([withApp], new Map([["redis:db_1", cache]]), everything);
  const hrefs = (q: string) => findJumps(targets, q).map((j) => ("href" in j ? j.href : "action" in j ? `action:${j.action}` : j.id));

  expect(hrefs("shop").slice(0, 3)).toEqual(["/dashboard/projects/prj_1", secrets, card]);
  expect(hrefs("shop logs")).toEqual(["/dashboard/projects/prj_1/logs", "/dashboard/projects/prj_1?place=settings&item=logs"]);
  expect(hrefs("previews")).toEqual(["/dashboard/previews", "/dashboard/projects/prj_1/previews"]);
  expect(hrefs("settings")).toEqual(["action:agent-settings", "/dashboard/projects/prj_1?place=settings", `${card}&place=settings`]);
  expect(hrefs("new")).toEqual(["action:new-project", "/dashboard/access/new", "/dashboard/orgs/new"]);
  expect(hrefs("token")).toEqual(["/dashboard/access", "/dashboard/access/new"]);
  expect(hrefs("sign out")).toEqual(["action:sign-out"]);
});

it("⌘K finds a project's environments by the names last seen, after the project's cards", () => {
  const envs = { prj_1: [{ slug: "development", name: "Development" }, { slug: "staging", name: "Staging" }, { slug: "production", name: "Production" }] };
  const targets = jumpTargets([project], new Map([["redis:db_1", cache]]), new Set(["redis"]), envs);
  const hrefs = (q: string) => findJumps(targets, q).map((j) => ("href" in j ? j.href : "action" in j ? `action:${j.action}` : j.id));

  expect(hrefs("production")).toEqual([`${secrets}&env=production`]);
  expect(hrefs("shop stag")).toEqual([`${secrets}&env=staging`]);
  expect(hrefs("shop").slice(0, 3)).toEqual(["/dashboard/projects/prj_1", secrets, card]);
  // None seen yet: nothing listed (⌘K fetches nothing to search).
  expect(findJumps(jumpTargets([project], new Map(), new Set()), "production")).toEqual([]);
});

it("⌘K shows everything of a name before the places of any one of them", () => {
  const twins = { ...project, resources: ["db_1", "db_2", "db_3"].map((ref) => ({ ...project.resources[0], ref })) };
  const all = new Map(twins.resources.map(({ ref }) => [`redis:${ref}`, { ...cache, ref, name: `cache-${ref.slice(3)}` }]));
  const found = (q: string) => findJumps(jumpTargets([twins], all, new Set(["redis"])), q).map((j) => j.label);
  expect(found("cache").slice(0, 3)).toEqual(["cache-1", "cache-2", "cache-3"]);
  expect(found("shop").slice(0, 5)).toEqual(["shop", "shop secrets", "cache-1", "cache-2", "cache-3"]);
});

it("⌘K shows a page known by a word before that place of every resource, however many there are", () => {
  const many = { ...project, resources: Array.from({ length: 9 }, (_, i) => ({ ...project.resources[0], ref: `db_${i}` })) };
  const all = new Map(many.resources.map(({ ref }) => [`redis:${ref}`, { ...cache, ref, name: `cache-${ref.slice(3)}` }]));
  const found = findJumps(jumpTargets([many], all, new Set(["redis"])), "keys").map((j) => j.label);
  expect(found.slice(0, 2)).toEqual(["Connections", "cache-0 Keys"]);
});

/** A page is found by the words a person would type for it, not only its name: "tokens", "billing",
 *  "passkeys", a project's "flows" and "alerts". A page's name still ranks first. */
it("⌘K finds a page by other words it's known by", () => {
  const targets = jumpTargets([withApp], new Map([["redis:db_1", cache]]), everything);
  const hrefs = (q: string) => findJumps(targets, q).map((j) => ("href" in j ? j.href : "action" in j ? `action:${j.action}` : j.id));

  expect(hrefs("tokens")).toEqual(["/dashboard/access"]);
  // The words the pages of Connections had before, and still have in the CLI and the API.
  expect(["new token", "audit log", "approvals", "connect a site"].map(hrefs)).toEqual(["new", "audit", "approvals", "site"].map((page) => [`/dashboard/access/${page}`]));
  expect(hrefs("billing")).toEqual(["/dashboard/settings/billing"]);
  expect(hrefs("passkeys")).toEqual(["/dashboard/account"]);
  expect(hrefs("invite")).toEqual(["/dashboard/invites", "/dashboard/people", "/dashboard/projects/prj_1/members"]);
  expect(hrefs("shop flows")).toEqual(["/dashboard/projects/prj_1/previews"]);
  expect(hrefs("alerts")).toEqual(["/dashboard/projects/prj_1?place=settings&item=notifications"]);
  expect(hrefs("organisation")).toEqual(["/dashboard/orgs/new"]);
});

it("⌘K has no page of what this rolld doesn't run, and none about apps for a project without one", () => {
  const paths = (p: WorkspaceProject, kinds: Set<ResourceView["kind"]>) => jumpTargets([p], new Map(), kinds).flatMap((j) => ("href" in j && j.href.startsWith("/dashboard/projects/prj_1") ? [j.href.slice(25)] : []));
  const always = ["", "?card=secrets", "/members", "?place=settings"];
  expect(paths(withApp, new Set(["redis"]))).toEqual(always);
  expect(paths(project, everything)).toEqual(["", "?card=secrets", "/previews", "/members", "?place=settings"]);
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
