import { beforeEach, expect, test, vi } from "vitest";
import type { ProjectCan, WorkspaceProject } from "@/lib/workspace-api";
import type { ResourceView } from "@/lib/workspace-resources";

const hold = vi.hoisted(() => ({ state: { projects: [] as unknown[], inventory: new Map<string, unknown>(), unread: new Set<string>() }, asked: [] as string[], buckets: {} as Record<string, object>, no: new Map<string, Error>(), homes: undefined as unknown }));
vi.mock("@/lib/workspace-api", async (real) => {
  const all = await real<typeof import("@/lib/workspace-api")>();
  return { ...all, workspaceApi: { ...all.workspaceApi, project: async (id: string) => (hold.state.projects as WorkspaceProject[]).find((p) => p.id === id) } };
});
vi.mock("@/lib/workspace-store", () => ({
  workspaceState: () => hold.state,
  refreshInventory: () => Promise.resolve(),
  workspace: {
    forget: (kind: string, ref: string) => void hold.state.inventory.delete(`${kind}:${ref}`),
    unplace: (_: string, kind: string, ref: string) => Promise.resolve(void hold.asked.push(`off ${kind} ${ref}`)),
    place: (_: string, kind: string, ref: string, x: number, y: number) => Promise.resolve(void hold.asked.push(`on ${kind} ${ref} ${x} ${y}`)),
    removeProject: (id: string, confirm: string) => {
      hold.asked.push(`project ${id} ${confirm}`);
      const no = hold.no.get(id);
      return no ? Promise.reject(no) : Promise.resolve();
    },
  },
}));
const del = (kind: string) => (ref: string) => {
  hold.asked.push(`${kind} ${ref}`);
  const no = hold.no.get(ref);
  return no ? Promise.reject(no) : Promise.resolve(null);
};
vi.mock("@/lib/apps-api", () => ({ appsApi: { remove: del("service") } }));
vi.mock("@/lib/redis-api", () => ({ redisApi: { remove: del("redis") } }));
vi.mock("@/lib/roll-api", async (real) => {
  const all = await real<typeof import("@/lib/roll-api")>();
  // A server without the list of what's at home in a project, unless a test has one.
  const callQuiet = async () => {
    if (hold.homes instanceof Error) throw hold.homes;
    if (!hold.homes) throw new all.ApiError("no such route", 404);
    return hold.homes;
  };
  return { ...all, api: { deleteProject: del("postgres") }, callQuiet };
});
vi.mock("@/lib/storage-api", () => ({ storageApi: { deleteBucket: del("bucket"), bucket: async (name: string) => ({ name, ...(hold.buckets[name] ?? { object_lock: {}, objects: 3, versions: 0 }) }) } }));
vi.mock("@/lib/code-api", () => ({ codeApi: { deleteRepo: del("repo") } }));

const { cutOff, deleteAll, deleteProject, forgetJob, lockedOf, thingsOf } = await import("./going");

const view = (kind: string, ref: string, more: object = {}) => ({ kind, ref, name: ref, sub: "", state: "online", stateLabel: "", meta: "", stats: [], facts: [], ...more }) as unknown as ResourceView;
const at = { x: 0, y: 0, added_at: 0 };
/** At home in the project it's in, and on no other canvas, unless `more` says otherwise. */
const project = (id: string, resources: [string, string, object?][]) => ({ id, name: id, description: "", icon: null, created_at: 0, resources: resources.map(([kind, ref, more]) => ({ kind, ref, ...at, shared: false, ...(!["bucket", "queue", "repo"].includes(kind) && { home: "here" }), ...more })) }) as WorkspaceProject;
const listed = (...all: ResourceView[]) => new Map(all.map((v) => [`${v.kind}:${v.ref}`, v]));
const shop = project("shop", [["bucket", "files"], ["postgres", "db"], ["redis", "cache"], ["service", "api"]]);
const inventory = () => listed(view("bucket", "files"), view("postgres", "db"), view("redis", "cache"), view("redis", "cache-dev", { parent: "cache" }), view("service", "api"));

/** What `shop` holds, by a server that says whose each thing is, with its buckets and queues ticked. */
const everything = (p = shop) => thingsOf(p, { projects: [p], inventory: inventory(), told: true, locked: new Map() }).map((t) => (t.ask ? { ...t, stays: undefined } : t));

beforeEach(() => {
  hold.state = { projects: [shop], inventory: inventory(), unread: new Set() };
  hold.asked = [];
  hold.no.clear();
  hold.homes = undefined;
  forgetJob("shop");
});

test("apps go first and what holds data last, a branch before what it's a branch of, and then the project", async () => {
  expect(await deleteAll(shop, everything())).toBe(true);
  expect(hold.asked).toEqual(["service api", "redis cache-dev", "redis cache", "postgres db", "bucket files", "project shop shop"]);
});

test("the first no stops it, the rest and the project stay, and going on doesn't ask twice for what's gone", async () => {
  hold.no.set("cache", new Error("somebody is using it"));
  const things = everything();
  expect(await deleteAll(shop, things)).toBe(false);
  expect(hold.asked).toEqual(["service api", "redis cache-dev", "redis cache"]);

  hold.no.clear();
  hold.asked = [];
  expect(await deleteAll(shop, things.filter((t) => t.kind !== "service"))).toBe(true);
  // A second delete of the app would have been for good.
  expect(hold.asked).toEqual(["redis cache", "postgres db", "bucket files", "project shop shop"]);
});

test("a closed tab leaves word of what was meant to go, until it's gone", async () => {
  expect(cutOff(shop, hold.state.inventory as Map<string, ResourceView>)).toBeUndefined();
  hold.no.set("db", new Error("somebody is using it"));
  await deleteAll(shop, everything());
  expect(cutOff(shop, hold.state.inventory as Map<string, ResourceView>)).toEqual({ meant: ["service:api", "redis:cache", "postgres:db", "bucket:files"], gone: 2 });
  forgetJob("shop");
  expect(cutOff(shop, hold.state.inventory as Map<string, ResourceView>)).toBeUndefined();
});

const homes = (...all: [string, string][]) => all.map(([kind, ref]) => ({ kind, ref, name: ref }));
const ours: [string, string][] = [["postgres", "db"], ["redis", "cache"], ["redis", "cache-dev"], ["service", "api"]];
test("nothing is deleted while the server names something the list doesn't, or can't say what's there", async () => {
  const things = everything();
  hold.homes = homes(...ours, ["redis", "sessions"]);
  expect(await deleteAll(shop, things)).toBe(false);
  forgetJob("shop");
  hold.homes = new Error("the connection broke");
  expect(await deleteAll(shop, things)).toBe(false);
  expect(hold.asked).toEqual([]);

  forgetJob("shop");
  hold.homes = homes(...ours);
  expect(await deleteAll(shop, things)).toBe(true);
});

test("what's at home here without a card is in the list, and what this person can't see keeps the project", () => {
  const all = new Map([...inventory(), ...listed(view("nosql", "carts"), view("redis", "sessions-staging", { parent: "sessions" }))]);
  const at = Object.fromEntries(thingsOf(shop, { projects: [shop], inventory: all, told: true, locked: new Map(), homes: homes(...ours, ["nosql", "carts"], ["stream", "orders"], ["redis", "sessions-staging"]) as never }).map((t) => [t.ref, t.held ?? t.note]));
  expect(at).toMatchObject({ db: undefined, carts: "It isn't on the canvas", orders: "You can't see it, so you can't delete it" });
  expect(at).not.toHaveProperty("cache-dev");
  // What it's a branch of went to another project, and it stayed.
  expect(at).toMatchObject({ "sessions-staging": "It isn't on the canvas" });
});

test("what came into it meanwhile keeps the project", async () => {
  const things = everything();
  hold.state.projects = [project("shop", [["bucket", "files"], ["postgres", "db"], ["redis", "cache"], ["service", "api"], ["service", "new"]])];
  expect(await deleteAll(shop, things)).toBe(false);
  expect(hold.asked).not.toContain("project shop shop");
});

test("says before it starts what can't go", async () => {
  const none = { can: [], ask: [], protected: [] };
  const said = { project: { can: [], ask: [], arrange: true, create: [] }, resources: { "service:api": { ...none, ask: ["delete"] }, "redis:cache": { ...none, can: ["read"] }, "postgres:db": { ...none, can: ["delete"] }, "bucket:files": { ...none, can: ["delete"] } }, until: null, next: null } as unknown as ProjectCan;
  const by = Object.fromEntries(thingsOf(shop, { projects: [shop], inventory: inventory(), told: true, said, locked: await lockedOf(["files"]) }).map((t) => [t.ref, t.held ?? t.ask ?? t.note]));
  // The bucket stays then. It can't be ticked, and holds nothing up.
  expect(by).toEqual({ api: "Somebody has to say yes first, on its own page", cache: "You may not delete it", db: undefined, files: "Its files can be locked, so delete it on its own page" });
  // One roll couldn't read isn't a no, and isn't offered either.
  const unread = { ...said, resources: { ...said.resources, "postgres:db": null } } as ProjectCan;
  expect(thingsOf(shop, { projects: [shop], inventory: inventory(), told: true, said: unread }).find((t) => t.ref === "db")?.held).toBe("roll couldn't read it just now");
});

test("a bucket goes along with files that could be locked and aren't, and not with one that is, or with a way in of its own", async () => {
  const lock = { object_lock: {}, objects: 3, versions: 0 };
  hold.buckets = { free: { ...lock, locked: false }, held: { ...lock, locked: true }, big: { ...lock, locked: null }, open: { object_lock: null, objects: 3, versions: 0, access_points: [{ name: "reports", object_lambda: [] }] } };
  expect([...(await lockedOf(["free", "held", "big", "open"])).entries()]).toEqual([
    ["held", "Something in it is locked, so it can't be deleted yet"],
    ["big", "Its files can be locked, so delete it on its own page"],
    ["open", "It has access points, so delete it on its own page"],
  ]);
});

test("a card whose bucket was deleted has nothing to delete", () => {
  const old = project("shop", [["bucket", "files", { deleted: true }]]);
  expect(thingsOf(old, { projects: [old], inventory: inventory(), told: true, locked: new Map() })).toMatchObject([{ ref: "files", stays: "Isn't there any more, or you can't see it" }]);
  // Nor does a deleted one hold the project up where the server can't say whose it was.
  const older = project("shop", [["redis", "gone"]]);
  expect(thingsOf(older, { projects: [older], inventory: inventory(), told: false })).toMatchObject([{ ref: "gone", stays: "Isn't there any more, or you can't see it" }]);
});

test("a bucket or a queue stays unless somebody ticks it, and its card doesn't keep the project", async () => {
  const mine = project("shop", [["bucket", "files", { x: 48, y: 96 }], ["redis", "sessions"]]);
  const all = listed(view("bucket", "files"), view("redis", "sessions"));
  hold.state = { projects: [mine], inventory: all, unread: new Set() };
  const things = thingsOf(mine, { projects: [mine], inventory: all, told: true, locked: new Map() });
  expect(things.find((t) => t.ref === "files")).toMatchObject({ ask: true, stays: "Stays", note: "It isn't on another canvas, but other apps may use it" });

  // rolld says no to a project that's the only one to show something, so the card goes first, and comes back when it says no all the same.
  hold.no.set("shop", new Error("something came into it"));
  await expect(deleteProject(mine, things)).rejects.toThrow("something came into it");
  expect(hold.asked).toEqual(["off bucket files", "project shop shop", "on bucket files 48 96"]);

  hold.no.clear();
  hold.asked = [];
  expect(await deleteAll(mine, things)).toBe(true);
  expect(hold.asked).toEqual(["redis sessions", "off bucket files", "project shop shop"]);
});

test("an app whose card was taken off the canvas goes with its project", async () => {
  const mine = project("shop", [["redis", "sessions"]]);
  const all = listed(view("redis", "sessions"), view("service", "worker", { project: "shop" }), view("service", "other", { project: "docs" }));
  hold.state = { projects: [mine], inventory: all, unread: new Set() };
  expect(await deleteAll(mine, thingsOf(mine, { projects: [mine], inventory: all, told: true }))).toBe(true);
  expect(hold.asked).toEqual(["service worker", "redis sessions", "project shop shop"]);
});

/** Everything a project can show without it being only its own. `sessions` is, and is the only one that may go. */
const mixed = () => {
  const mine = project("shop", [["repo", "acme/shop"], ["postgres", "theirs", { home: "elsewhere", shared: true }], ["redis", "hidden", { home: "elsewhere" }], ["bucket", "both"], ["queue", "unseen", { shared: true }], ["nosql", "nobodys", { home: undefined }], ["redis", "sessions"]]);
  const docs = project("docs", [["postgres", "theirs"], ["bucket", "both"]]);
  const all = listed(view("repo", "acme/shop"), view("postgres", "theirs"), view("redis", "hidden"), view("bucket", "both"), view("queue", "unseen"), view("nosql", "nobodys"), view("redis", "sessions"));
  return { mine, docs, all };
};

test("a repository, and whatever isn't this project's alone, stays: no delete is ever asked for it", async () => {
  const { mine, docs, all } = mixed();
  hold.state = { projects: [mine, docs], inventory: all, unread: new Set() };
  const things = thingsOf(mine, { projects: [mine, docs], inventory: all, told: true });
  expect(Object.fromEntries(things.map((t) => [t.ref, t.stays]))).toEqual({
    "acme/shop": "Stays with acme",
    theirs: "Stays, it's in docs",
    hidden: "Stays, it's another project's",
    both: "Stays, it's in docs too",
    unseen: "Stays, it's on another project's canvas too",
    nobodys: "Stays, roll can't say whose it is",
    sessions: undefined,
  });
  expect(await deleteAll(mine, things)).toBe(true);
  expect(hold.asked).toEqual(["redis sessions", "off nosql nobodys", "project shop shop"]);
});

test("what's at home here and on another canvas too keeps the project, and so does a server that doesn't say whose things are", () => {
  const both = project("shop", [["postgres", "db"]]);
  const docs = project("docs", [["postgres", "db", { home: "elsewhere" }]]);
  const held = (p: WorkspaceProject, others: WorkspaceProject[], told: boolean) => thingsOf(p, { projects: [p, ...others], inventory: inventory(), told }).map((t) => t.held);
  expect(held(both, [docs], true)).toEqual(["It's in docs too, so it stays. Only roll's admins can move it for now"]);
  expect(held(both, [{ ...docs, role: "viewer" } as WorkspaceProject], true)).toEqual(["It's in docs too, so it stays"]);
  // Handed to docs, it no longer holds shop: only where the person manages docs.
  const homes = (role: string) => thingsOf(both, { projects: [both, { ...docs, role } as WorkspaceProject], inventory: inventory(), told: true, admin: true })[0].homes?.map((p) => p.name);
  expect([homes("admin"), homes("viewer")]).toEqual([["docs"], undefined]);
  expect(thingsOf(project("shop", [["postgres", "db", { home: "elsewhere", shared: true }]]), { projects: [both, docs], inventory: inventory(), told: true })[0].stays).toBe("Stays, it's in docs");
  const old = thingsOf(project("shop", [["postgres", "db", { home: undefined, shared: undefined }], ["bucket", "files", { shared: undefined }]]), { projects: [], inventory: inventory(), told: false, locked: new Map() });
  expect(old.map((t) => [t.held, t.stays, t.ask])).toEqual([["roll can't say yet whether it's only this project's", undefined, undefined], [undefined, "Stays", undefined]]);
});

test("what got another home, or came onto another canvas, while the question stood there isn't deleted", async () => {
  const things = everything();
  hold.state.projects = [project("shop", [["bucket", "files"], ["postgres", "db", { home: "elsewhere" }], ["redis", "cache"], ["service", "api"]])];
  expect(await deleteAll(shop, things)).toBe(false);
  expect(hold.asked).toEqual(["service api", "redis cache-dev", "redis cache"]);

  forgetJob("shop");
  hold.asked = [];
  hold.state = { projects: [shop, project("docs", [["service", "api"]])], inventory: inventory(), unread: new Set() };
  expect(await deleteAll(shop, things)).toBe(false);
  expect(hold.asked).toEqual([]);
});
