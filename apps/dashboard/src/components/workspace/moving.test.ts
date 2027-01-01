import { beforeEach, expect, test, vi } from "vitest";
import { ApiError } from "@/lib/roll-api";
import type { ProjectCan, WorkspaceProject } from "@/lib/workspace-api";

const said = vi.hoisted(() => ({ asked: [] as string[], no: "" }));
const does = (what: string) => (said.asked.push(what), [what, what.split(" ")[0]].includes(said.no) ? Promise.reject(new Error("not now")) : Promise.resolve());
vi.mock("@/lib/workspace-api", async (real) => {
  const all = await real<typeof import("@/lib/workspace-api")>();
  return { ...all, workspaceApi: { ...all.workspaceApi, setHome: (id: string, kind: string, ref: string, yes?: string) => does(`home ${id} ${kind} ${ref}${yes ? ` ${yes}` : ""}`) } };
});
vi.mock("@/lib/workspace-store", () => ({
  workspaceState: () => ({ projects: [], inventory: new Map<string, object>([["service:svc_1", { name: "api" }], ["redis:cache-dev-try", { kind: "redis", ref: "cache-dev-try", parent: "cache-dev" }]]) }),
  workspace: { place: (id: string, kind: string, ref: string) => does(`card ${id} ${kind} ${ref}`), reread: (id: string) => does(`read ${id}`) },
}));

// What the server answers, by its path; the rest isn't there.
const answers = vi.hoisted(() => new Map<string, unknown>());
vi.mock("@/lib/roll-api", async (real) => ({ ...(await real<object>()), callQuiet: async (path: string) => answers.get(path) ?? Promise.reject(Object.assign(new Error("not there"), { status: 500 })) }));
const stops = vi.hoisted(() => vi.fn());
vi.mock("@/lib/secrets-api", async (real) => ({ ...(await real<object>()), moveStops: stops }));

const { askOf, askThenGo, CardStayed, goesTo, letsIn, moveCard, usesOf, whyNot } = await import("./moving");

const project = (name: string, resources: [string, string, object?][] = [], more: object = {}) => ({ id: name, name, owner: "org_1", role: "admin", description: "", icon: null, created_at: 0, resources: resources.map(([kind, ref, r]) => ({ kind, ref, x: 0, y: 0, added_at: 0, shared: false, ...r })), ...more }) as WorkspaceProject;
const docs = project("docs");
const cache = { kind: "redis" as const, ref: "cache", name: "cache", under: ["cache-dev"] };
beforeEach(() => {
  said.asked = [];
  said.no = "";
});

test("who gets in moves before the card, its branches' too, and a card that didn't follow is told apart from nothing having moved", async () => {
  const shop = project("shop", [["redis", "cache", { home: "here" }]]);
  await moveCard(cache, shop, docs);
  expect(said.asked).toEqual(["home docs redis cache-dev", "home docs redis cache", "card docs redis cache"]);

  said.no = "card";
  await expect(moveCard(cache, shop, docs)).rejects.toBeInstanceOf(CardStayed);

  said.asked = [];
  said.no = "home docs redis cache";
  await expect(moveCard(cache, shop, docs)).rejects.not.toBeInstanceOf(CardStayed);
  // Its branch had gone before it, and comes back: never half of it in each project.
  expect(said.asked).toEqual(["home docs redis cache-dev", "home docs redis cache", "home shop redis cache-dev"]);
});

test("a refused move opens what the server points at, and nothing it only names", () => {
  const said = "api in shop uses it. Take it out there, or move api first.";
  const no = (body?: object, status = 409) => whyNot(new ApiError(said, status, "in_use", body));
  expect(no({ at: { kind: "service", ref: "svc_1", project: "shop" } })).toEqual({ why: said, at: { name: "api", href: "/dashboard/projects/shop?card=service:svc_1" }, no: true });
  expect(no({ at: null })).toEqual({ why: said, at: undefined, no: true });
  // What may work the next time is told apart from what won't.
  expect(whyNot(new Error("its node is starting"))).toEqual({ why: "Its node is starting.", at: undefined, no: false });
});

test("what has no home, or has it in another project, only moves its card, and the question promises no more", async () => {
  const files = { kind: "bucket" as const, ref: "files", name: "files", under: [] };
  await moveCard(files, project("shop", [["bucket", "files"]]), docs);
  await moveCard(cache, project("shop", [["redis", "cache", { home: "elsewhere" }]]), docs);
  expect(said.asked).toEqual(["card docs bucket files", "card docs redis cache"]);

  const ask = (it: Parameters<typeof askOf>[0], home?: "here", uses: Parameters<typeof askOf>[3] = { apps: [], keys: [], unread: false }) => askOf(it, project("shop"), docs, uses, { home, card: true }).map((s) => (typeof s === "string" ? s : `[${s.name}]`)).join("").replaceAll("\n", " ");
  const app = (name: string) => ({ name, href: `/dashboard/projects/shop?card=service:${name}` });
  expect(ask(files, undefined, { apps: [app("api")], keys: [], unread: false })).toBe("Move files to docs? Only its card moves: who can open it stays as it is. [api] in shop goes on using it.");
  expect(ask(cache, "here", { apps: [app("api"), app("worker")], keys: [{ name: "REDIS_URL", href: "/dashboard/projects/shop?card=secrets&item=/REDIS_URL" }], unread: false })).toBe(
    "Move cache to docs? Everybody in docs gets in, by their role there, and whoever is only in shop doesn't any more. [api] and [worker] in shop use it. [REDIS_URL] in shop's Secrets comes from it and can't be read any more.",
  );
});

test("a queue host's logins keep working in its new project, and the question says how many", async () => {
  const jobs = { kind: "queue" as const, ref: "vh_1", name: "jobs", under: [] };
  const ask = (logins: number | null, home?: "here") => askOf(jobs, project("shop"), docs, { apps: [], keys: [], unread: false, logins }, { home, card: true }).join("").replaceAll("\n", " ");
  const moved = "Move jobs to docs? Everybody in docs gets in, by their role there, and whoever is only in shop doesn't any more.";
  expect(ask(3, "here")).toBe(`${moved} 3 logins keep working after the move. Check them in Logins.`);
  expect(ask(1, "here")).toBe(`${moved} 1 login keeps working after the move. Check it in Logins.`);
  expect(ask(null, "here")).toBe(`${moved} Its logins keep working after the move. Check them in Logins.`);
  expect(ask(0, "here")).toBe(moved);
  // A server that says no home for it: who can open it doesn't change.
  expect(ask(3)).toBe("Move jobs to docs? Only its card moves: who can open it stays as it is.");
  await moveCard(jobs, project("shop", [["queue", "vh_1"]]), docs);
  await moveCard(jobs, project("shop", [["queue", "vh_1", { home: "here" }]]), docs);
  expect(said.asked).toEqual(["card docs queue vh_1", "home docs queue vh_1", "card docs queue vh_1"]);
});

test("the question names what loses its login, once", async () => {
  const link = { kind: "redis", ref: "cache" };
  answers.set("/v1/apps/services?project=shop", [{ id: "svc_1", name: "api", project: "shop", links: [link] }, { id: "svc_2", name: "worker", project: "shop", links: [link] }]);
  answers.set("/v1/secrets/projects/shop/grid?all=true", { truncated: false, grids: [{ path: "/services/svc_1", rows: [{ key: "REDIS_URL", cells: { production: { link } } }] }, { path: "/", rows: [{ key: "CACHE_URL", cells: { production: { link } } }] }] });
  const shop = project("shop", [["redis", "cache", { home: "here" }]]);
  const ask = async () => askOf(cache, shop, docs, await usesOf(shop, cache, "here"), { home: "here", card: true }).map((s) => (typeof s === "string" ? s : `[${s.name}]`)).join("").replaceAll("\n", " ");
  const moved = "Move cache to docs? Everybody in docs gets in, by their role there, and whoever is only in shop doesn't any more.";

  stops.mockImplementation(async (_, ref) => ({ project: "shop", stops: ref === "cache" ? [{ environment: "production", path: "/services/svc_1", key: "REDIS_URL", mode: "managed" }] : [], more: 0 }));
  expect(await ask()).toBe(`${moved} api in shop loses its login to cache. [worker] in shop uses it. [CACHE_URL] in shop's Secrets comes from it and can't be read any more.`);
  expect(stops.mock.calls).toEqual([["redis", "cache"], ["redis", "cache-dev"]]);

  // A server that can't tell is no promise that anything goes on.
  stops.mockRejectedValue(new Error("no such route"));
  expect(await ask()).toContain("roll can't tell what stops working in shop by this. [api] and [worker] in shop use it.");
});

test("what uses it is told as the server says it, a no is said without a question, and a list that grew is asked again", async () => {
  const at = "/v1/workspace/projects/docs/homes/redis/cache";
  const in_ = { id: "shop", name: "shop" };
  const app = (name: string, more: object = {}) => ({ what: "app", id: `svc_${name}`, name, project: in_, deleted: false, keeps: false, copies: [], ...more });
  const says = (uses: object[], more: object = {}) => ({ from: in_, refused: null, uses, more: false, yes: uses.length ? "list1" : null, ...more });
  answers.set(at, says([app("api", { copies: [{ environment: "staging", goes: false }] }), app("old", { deleted: true }), app("ops", { keeps: true }), { what: "logs", project: in_, keeps: true }], { more: true }));
  answers.set(at + "-dev", says([app("api")], { yes: "dev1" }));
  const shop = project("shop", [["redis", "cache", { home: "here" }]]);
  const asked: string[] = [];
  const go = (then: Parameters<typeof askThenGo>[2]["go"], it: typeof cache = cache) =>
    askThenGo(it, docs, { homes: true, ask: async (goes, asks) => (asked.push(askOf(goes, shop, docs, await usesOf(shop, goes, undefined, asks), { home: "here", card: true }).map((s) => (typeof s === "string" ? s : `[${s.name}]`)).join("").replaceAll("\n", " ")), true), go: then });

  expect(await go((goes, yes) => moveCard(goes, shop, docs, yes))).toBe(true);
  expect(said.asked).toEqual(["home docs redis cache-dev dev1", "home docs redis cache list1", "card docs redis cache"]);
  expect(asked[0]).toContain("[api] in shop can't use it any more from its next start on. [ops] in shop goes on using it. [old] in shop is deleted, and comes back without it. Staging of [api] has a copy of its own, which stays in shop with its data. The logs of shop go on being sent there. Apps in projects you're not in use it too.");

  // Something was linked while the question stood there.
  let tries = 0;
  expect(await go(async () => void (tries++ || (await Promise.reject(new ApiError("something else uses it now", 409, "uses")))))).toBe(true);
  expect([tries, asked.length]).toEqual([2, 3]);

  // Staging's own copy is a branch of it, and stays with what was branched from that.
  said.asked = [];
  answers.set(at + "-dev", says([], { refused: { code: "environment_copy", error: "It's the data of staging of api in shop." } }));
  answers.set(at + "-dev-try", says([]));
  await go((goes, yes) => moveCard(goes, shop, docs, yes), { ...cache, under: ["cache-dev-try", "cache-dev"] });
  expect(said.asked).toEqual(["home docs redis cache list1", "card docs redis cache"]);

  answers.set(at, says([], { refused: { code: "in_use", error: "It's the data of staging of api in shop." } }));
  await expect(go(async () => {})).rejects.toThrow("It's the data of staging of api in shop.");
  expect(asked).toHaveLength(4);
});

test("the members are let in to what's at home nowhere, by roll's admins only", () => {
  const shop = project("shop", [["redis", "cache", { home: "nowhere" }], ["redis", "mine", { home: "here" }], ["bucket", "files"], ["tasks", "default", { home: "nowhere" }], ["redis", "untold"], ["stream", "events", { home: "nowhere" }]]);
  const offered = (admin: boolean, products?: string[]) => shop.resources.filter((r) => letsIn(shop, r, { admin, products })).map((r) => r.ref);
  expect(offered(true, ["redis"])).toEqual(["cache"]);
  expect(offered(false, ["redis"])).toEqual([]);
  // One that belongs to an owner of the project opens for its people as it is.
  const said = { resources: { "redis:cache": { can: ["admin"], ask: [], protected: null, members: true } } } as unknown as ProjectCan;
  expect(letsIn(shop, shop.resources[0], { admin: true, products: ["redis"], said })).toBe(false);
  // A home lets nobody in to what members can't open at all, and that isn't promised before it's known.
  expect(offered(true, ["redis", "streams"])).toEqual(["cache", "events"]);
  expect(offered(true)).toEqual([]);
  const events = { kind: "stream" as const, ref: "events", name: "events", under: [] };
  expect(askOf(events, shop, docs, { apps: [], keys: [], unread: false, shut: true }, { home: "here", card: true }).join("").replaceAll("\n", " ")).toBe("Move events to docs? It belongs to docs from then on. Members can't open it yet, here or there.");
});

test("only a project somebody manages is offered, another owner's for what's at home here, and nothing to those the server would refuse", async () => {
  const shop = project("shop", [["redis", "cache", { home: "here" }], ["service", "api", { home: "here" }], ["bucket", "files"], ["redis", "elsewheres", { home: "elsewhere" }]]);
  const [redis, api, bucket, elsewhere] = shop.resources;
  const theirs = project("theirs", [], { owner: "org_2", org: { id: "org_2", name: "acme", display_name: "Acme" } });
  const all = [theirs, shop, docs, project("seen", [], { role: "viewer" })];
  const to = (r: typeof redis, admin: boolean, from = shop) => goesTo(from, r, all, { admin }).map((p) => p.name);
  for (const admin of [true, false]) expect(to(redis, admin)).toEqual(["docs", "theirs"]);
  expect(to(api, false)).toEqual(["docs"]);
  expect([to(bucket, true), to(bucket, false), to(elsewhere, false)]).toEqual([["docs"], [], []]);
  expect(to(redis, true, { ...shop, role: "developer" })).toEqual([]);
  // To another owner its card goes along on the server.
  said.asked = [];
  await moveCard({ ...cache, under: [] }, shop, theirs);
  expect(said.asked).toEqual(["home theirs redis cache", "read shop", "read theirs"]);
  // The question says who pays from then on.
  const asked = (p: WorkspaceProject) => askOf(cache, shop, p, { apps: [], keys: [], unread: false }, { home: "here", card: true }).join("");
  expect(asked(theirs)).toContain("Acme pays for it from then on.");
  expect(asked(docs)).not.toContain("pays");
});
