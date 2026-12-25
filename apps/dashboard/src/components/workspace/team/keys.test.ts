import { afterEach, expect, it, vi } from "vitest";
import type { PlacedResource, Role } from "@/lib/workspace-api";
import { ApiError, callQuiet } from "@/lib/roll-api";
import { madeBy, madeWhile } from "./keys";
import { knewSecrets, openedBy } from "./opened";

vi.mock("@/lib/roll-api", async (real) => ({ ...(await real<object>()), callQuiet: vi.fn() }));
afterEach(() => vi.clearAllMocks());

const card = (kind: PlacedResource["kind"], ref: string) => ({ kind, ref }) as PlacedResource;
const way = (role: Role) => ({ role, environments: null });
const lee = { kind: "person", id: "usr_3", name: "lee" };

it("finds the keys somebody made themselves or with a token of theirs, never an app's they linked, and says what it couldn't read", async () => {
  const answers: Record<string, unknown> = {
    "/t/tsk_1/v1/tasks/api-keys": [
      { id: "key_1", name: "ci", by: lee },
      { id: "key_2", name: "worker", by: { kind: "operator", id: "operator", name: "operator" } },
      { id: "key_3", name: "old", by: null },
      { id: "key_4", name: "roll apps svc_api", by: { kind: "app", id: "svc_api", name: "api", person: "usr_3" } },
    ],
    "/v1/search/clusters/srch_1/keys": { keys: [{ id: "a", name: "site", kind: "browser", by: { kind: "token", id: "tok_1", name: "laptop", person: "usr_3" } }] },
    "/v1/apps/services/svc_1/environments": [{ name: "staging", hook: true, hook_id: "9f2c", hook_by: lee }, { name: "production", hook: true, hook_by: { ...lee, id: "usr_2" } }],
  };
  vi.mocked(callQuiet).mockImplementation(async (path) => {
    if (path in answers) return answers[path] as never;
    throw new ApiError("no", path.includes("hidden") ? 403 : 503);
  });
  const made = await madeBy([{ user: "usr_3", ways: [way("developer")] }], [card("tasks", "tsk_1"), card("postgres", "hidden"), card("search", "srch_1"), card("search", "hidden"), card("bucket", "assets"), card("service", "svc_1")]);
  expect(made.keys.map((k) => k.end)).toEqual(["/t/tsk_1/v1/tasks/api-keys/key_1", "/v1/search/clusters/srch_1/browser-keys/a", "/v1/apps/services/svc_1/environments/staging/hook?id=9f2c"]);
  expect([made.unnamed, made.unheard]).toEqual([1, ["bucket:assets"]]);
});

it("finds the keys made while somebody had a role, and counts one that says neither by whom nor when", async () => {
  const [from, to] = [1_766_570_400_500, 1_766_574_000_000];
  const key = (id: string, created_at: number, by: object | null = lee) => ({ id, name: id, kind: "key", created_at, by });
  const at = Math.floor(from / 1000);
  const answers: Record<string, unknown> = {
    // To the second: the first one was made right as it began.
    "/v1/search/clusters/srch_1/keys": { keys: [key("first", at), key("before", at - 60), key("after", to / 1000 + 60), key("theirs", at + 60, { ...lee, id: "usr_2" }), key("nobodys", at + 60, null), key("old", at - 60, null)] },
    "/v1/apps/services/svc_1/environments": [{ name: "production", hook: true, hook_id: "9f2c", hook_by: lee }, { name: "staging", hook: true, hook_by: null }],
  };
  vi.mocked(callQuiet).mockImplementation(async (path) => {
    if (path in answers) return answers[path] as never;
    throw new ApiError("no", 503);
  });
  const made = await madeWhile({ user: "usr_3", environment: "production", granted_at: from, until: to, ended_at: null }, [card("search", "srch_1"), card("service", "svc_1"), card("stream", "clicks"), card("redis", "cache")]);
  expect(made.keys.map((k) => k.name)).toEqual(["first", "Deploy address"]);
  expect([made.unnamed, made.unheard]).toEqual([1, ["stream:clicks"]]);
});

it("says whose shared password somebody could see, by their role or by what they opened before", async () => {
  const open: Record<string, unknown> = {
    "/v1/redis/databases/cache": { protected: false },
    "/v1/redis/databases/sessions": { protected: true },
    "/v1/projects/main/opened?by=usr_3&limit=200": { rows: [{ how: "rows", refused: false }], next: "a" },
    "/v1/projects/main/opened?by=usr_3&limit=200&cursor=a": { rows: [{ how: "app-role", refused: false }], next: null },
    "/v1/projects/other/opened?by=usr_3&limit=200": { rows: [{ how: "app-role", refused: true }], next: null },
  };
  vi.mocked(callQuiet).mockImplementation(async (path) => {
    if (path in open) return open[path] as never;
    throw new ApiError("no", 404);
  });
  const cards = [card("redis", "cache"), card("redis", "sessions"), card("postgres", "main"), card("postgres", "other"), card("search", "srch_1")];
  const knows = async (...roles: Role[]) => (await madeBy([{ user: "usr_3", ways: roles.map(way) }], cards)).knows;
  expect(await knows("developer")).toEqual(["redis:cache", "postgres:main"]);
  expect(await knows("viewer")).toEqual(["postgres:main"]);
  expect(await knows("viewer", "admin")).toHaveLength(5);
  // An admin has seen a Tasks server's signing keys too, once Tasks is open to a project's people. Never the operator's own server.
  cards.push(card("tasks", "tsk_1"), card("tasks", "default"));
  open["/v1/workspace/roles"] = { products: ["redis"] };
  expect(await knows("admin")).not.toContain("tasks:tsk_1");
  open["/v1/workspace/roles"] = { products: ["redis", "tasks"] };
  expect(await knows("admin")).toContain("tasks:tsk_1");
  expect(await knows("admin")).not.toContain("tasks:default");
  expect(await knows("developer")).not.toContain("tasks:tsk_1");
});

it("says for a whole group what each of them made, and whose password one of them saw", async () => {
  const jonas = { kind: "person", id: "usr_6", name: "jonas" }, iris = { ...jonas, id: "usr_2", name: "iris" };
  const row = (by: object) => ({ how: "app-role", refused: false, by });
  const answers: Record<string, unknown> = {
    "/v1/search/clusters/srch_1/keys": { keys: [lee, jonas, iris].map((by, i) => ({ id: `k${i}`, name: `key${i}`, kind: "key", by })) },
    "/v1/projects/main/opened?limit=200": { rows: [row(iris), row({ kind: "token", id: "tok_1", name: "laptop", person: "usr_6" })], next: null },
    "/v1/projects/other/opened?limit=200": { rows: [row(iris)], next: null },
  };
  vi.mocked(callQuiet).mockImplementation(async (path) => {
    if (path in answers) return answers[path] as never;
    throw new ApiError("no", 404);
  });
  const made = await madeBy(["usr_3", "usr_6"].map((user) => ({ user, ways: [way("viewer")] })), [card("search", "srch_1"), card("postgres", "main"), card("postgres", "other")]);
  expect(made.keys.map((k) => [k.name, k.maker])).toEqual([["key0", "usr_3"], ["key1", "usr_6"]]);
  expect(made.knows).toEqual(["postgres:main"]);
});

it("says who could read a project's secrets, and at least how many they opened", async () => {
  const seen = (actor: string, action: string, path: string | null, keys: string[]) => ({ actor, action, path, keys });
  const rows = [seen("usr_3", "secrets.reveal", "/pay", ["STRIPE"]), seen("usr_3", "secrets.export", "/pay", ["STRIPE", "KLARNA"]), seen("usr_3", "secrets.reveal", "/", ["STRIPE"]), seen("usr_2", "project.backup", null, ["ACME account"])];
  const environments = [{ slug: "staging", protected: false, secrets: 0 }, { slug: "production", protected: true, secrets: 3 }];
  vi.mocked(callQuiet).mockImplementation(async (path) => {
    if (path.startsWith("/v1/secrets/projects/closed")) throw new ApiError("no", 403);
    const actor = new URL(path, "http://x").searchParams.get("actor");
    return (path.includes("/audit") ? rows.filter((r) => !actor || r.actor === actor) : { environments }) as never;
  });
  const says = async (project: string, user: string, ...ways: { role: Role; environments: string[] | null }[]) => {
    const known = await openedBy(project, [{ user, ways }]);
    return known && knewSecrets("lee", known);
  };
  expect(await says("prj_1", "usr_9", way("admin"))).toBe("lee could read this project's secrets.");
  expect(await says("prj_1", "usr_3", way("admin"))).toBe("lee could read this project's secrets, and opened at least 3 in the last 90 days.");
  // Nothing is in Staging, and Production is protected: a developer reads it only where it's named. What they opened before they still know.
  expect(await says("prj_1", "usr_9", way("developer"))).toBeUndefined();
  expect(await says("prj_1", "usr_9", { role: "developer", environments: ["production"] })).toBe("lee could read this project's secrets.");
  expect(await says("prj_1", "usr_3", way("viewer"))).toBe("lee opened at least 3 of this project's secrets in the last 90 days.");
  expect(await says("prj_1", "usr_2", way("viewer"))).toBe("lee took a backup of all this project's secrets in the last 90 days.");
  expect(await says("closed", "usr_3", way("admin"))).toBeUndefined();
  // Where rolld says whose a token is, what they read with one counts too, and the number is all of it.
  const told = (path: string) => rows.filter((r) => r.actor === "usr_3" || r.actor === "token:tok_1").map((r) => ({ ...r, person: new URL(path, "http://x").searchParams.get("person") }));
  rows.push(seen("token:tok_1", "secrets.export", "/", ["SENTRY"]));
  vi.mocked(callQuiet).mockImplementation(async (path) => (path.includes("/audit") ? told(path) : { environments }) as never);
  expect(await says("prj_1", "usr_3", way("admin"))).toBe("lee could read this project's secrets, and opened 4 in the last 90 days.");
});

it("finds a stream's keys and a queue host's logins, but none that Secrets made, and leaves out a server that has no such list", async () => {
  const answers: Record<string, unknown> = {
    "/v1/streams/st_1/keys": [{ username: "k1", label: "api", created_at: 1000, made_by: "usr_3" }, { username: "k2", label: "ci", created_at: 1000, made_by: "token:tok_1" }, { username: "k3", label: "old", created_at: 1000, made_by: null }],
    "/v1/queues/vhosts/vh_1/logins": { logins: [{ name: "mailer", link: false, made_by: "usr_3", made_ms: 5 }, { name: "roll-k7m2qpxwe4ab", link: true, made_by: "usr_3" }], more: 0 },
  };
  vi.mocked(callQuiet).mockImplementation(async (path) => {
    if (path in answers) return answers[path] as never;
    throw new ApiError("no", 404);
  });
  const made = await madeBy([{ user: "usr_3", ways: [way("admin")] }], [card("stream", "st_1"), card("queue", "vh_1"), card("queue", "older")]);
  expect(made.keys.map((k) => [k.name, k.end])).toEqual([["api", "/v1/streams/st_1/keys/k1"], ["mailer", "/v1/queues/vhosts/vh_1/logins/mailer"]]);
  expect([made.unnamed, made.unheard]).toEqual([1, []]);
});
