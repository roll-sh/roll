import { afterEach, describe, expect, it, vi } from "vitest";

/** rolld as far as the workspace needs it: Redis, buckets and the workspace API. */
function fakeRolld() {
  // The live feed: a stream the test writes events into, and the URLs it was opened at.
  const feed = {
    urls: [] as string[],
    controller: null as ReadableStreamDefaultController<Uint8Array> | null,
    send(cursor: string, ev: { project: string; kind: string; data: Record<string, unknown> }) {
      const line = JSON.stringify({ cursor, at: 5, ...ev, data: { actor: "usr_bot", ...ev.data } });
      feed.controller?.enqueue(new TextEncoder().encode(`id: ${cursor}\ndata: ${line}\n\n`));
    },
  };
  // A database a bot makes between the dashboard's read of the feed's head and its read of the
  // projects: the projects it reads never have it, and the head after it is `c8`.
  let headAfterProjects = false;
  const placed: { kind: string; ref: string; x: number; y: number }[] = [];
  // Whether moving a card is refused.
  let refuses = false;
  const redis: { id: string; name: string }[] = [];
  // A read of the projects can be held, to overlap a write; so can Redis's list.
  let gate: Promise<void> | null = null;
  let redisGate: Promise<void> | null = null;
  // What Redis's list answers: the databases, or a refusal (a member who isn't an admin) or a failure.
  let redisAnswer: 200 | 403 | 500 = 200;
  /** A database of somebody else's: nobody here sees it, and its name is gone. */
  let unseen = "";
  /** The next create is done and its answer lost. */
  let loses = false;
  const json = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
  const fetch = vi.fn(async (input: string, init?: RequestInit) => {
    const { pathname: path } = new URL(input);
    const method = init?.method ?? "GET";
    const body = init?.body ? JSON.parse(String(init.body)) : undefined;
    if (path === "/v1/info") return json({ version: "t", node: "n", products: ["redis", "storage"] });
    if (path === "/v1/workspace/feed") {
      const accept = new Headers(init?.headers).get("accept") ?? "";
      if (!accept.includes("text/event-stream")) return json({ events: [], next: headAfterProjects ? "c8" : "c7" });
      feed.urls.push(input);
      const from = new URL(input).searchParams.get("after");
      const stream = new ReadableStream<Uint8Array>({
        start: (c) => {
          feed.controller = c;
          // The stream from `c7` has what was written at `c8`.
          if (from === "c7") feed.send("c8", { project: "prj_a", kind: "resource.placed", data: { kind: "redis", ref: "rdb_between", x: 600, y: 0, added_at: 4, moved: false, provisioning: null } });
        },
      });
      return new Response(stream, { headers: { "content-type": "text/event-stream" } });
    }
    if (path === "/v1/workspace/projects") {
      headAfterProjects = true;
      const now = placed.map((r) => ({ ...r, added_at: 1 }));
      await gate;
      return json([{ id: "prj_a", name: "shop", created_at: 1, resources: now }]);
    }
    if (path === "/v1/workspace/projects/prj_a" && method === "GET") return json({ id: "prj_a", name: "shop", created_at: 1, resources: placed.map((r) => ({ ...r, added_at: 1 })) });
    const put = path.match(/^\/v1\/workspace\/projects\/prj_a\/resources\/(\w+)\/(.+)$/);
    if (put && method === "PUT") {
      const at = placed.findIndex((r) => r.kind === put[1] && r.ref === decodeURIComponent(put[2]));
      if (at >= 0) placed.splice(at, 1);
      placed.push({ kind: put[1], ref: decodeURIComponent(put[2]), ...body });
      return json({ kind: put[1], ref: decodeURIComponent(put[2]), ...body, added_at: 2 });
    }
    if (path === "/v1/workspace/projects/prj_a/canvas" && method === "PATCH") {
      if (refuses) return json({ error: "You may only look at this project", code: "forbidden" }, 403);
      const to = Object.entries(body.positions as Record<string, { x: number; y: number }>).map(([key, spot]) => ({ card: placed.find((r) => `${r.kind}:${r.ref}` === key), key, spot }));
      for (const { card, spot } of to) if (card) Object.assign(card, spot);
      return json({ moved: to.filter((t) => t.card).length, missing: to.filter((t) => !t.card).map((t) => t.key) });
    }
    if (path === "/v1/redis/databases" && method === "POST") {
      if (redis.some((d) => d.name === body.name) || body.name === unseen) return json({ error: `a database named ${body.name} already exists` }, 409);
      const db = { id: `rdb_${redis.length + 1}`, name: body.name };
      redis.push(db);
      if (loses) {
        loses = false;
        throw new TypeError("Failed to fetch");
      }
      return json(db, 201);
    }
    if (path === "/v1/redis/databases") await redisGate;
    if (path === "/v1/redis/databases") return redisAnswer === 200 ? json(redis.map(redisDb)) : json({ error: "no", code: redisAnswer === 403 ? "operator_only" : undefined }, redisAnswer);
    if (path === "/v1/storage/buckets" && method === "POST") return json({ error: "a bucket named shop-files exists" }, 409);
    if (path === "/v1/storage/buckets") return json([]);
    if (path.endsWith("/usage")) return json({ cost: { total_usd: 0 } });
    return json({ error: "not here" }, 404);
  });
  const hold = () => {
    let release = () => {};
    gate = new Promise((r) => (release = r));
    return () => {
      gate = null;
      release();
    };
  };
  const holdRedis = () => {
    let release = () => {};
    redisGate = new Promise((r) => (release = r));
    return () => {
      redisGate = null;
      release();
    };
  };
  return { fetch, placed, redis, hold, holdRedis, taken: (name: string) => (unseen = name), lose: () => (loses = true), answer: (s: 200 | 403 | 500) => (redisAnswer = s), refuse: (on: boolean) => (refuses = on), feed };
}

const redisDb = (d: { id: string; name: string }) => ({
  ...d,
  host: "cache.roll.internal",
  port: 6379,
  redis_url: "redis://default:secret@cache.roll.internal:6379",
  rest_url: "",
  rest_token: "",
  region: "us-east-1",
  parent_id: null,
  parent_at: null,
  created_at: 1,
  protected: false,
  status: { state: "idle" },
  replicas: [],
  max_memory_mb: 256,
  eviction_policy: "noeviction",
  durability: "async",
  idle_timeout_s: 300,
  history_retention_s: 0,
});

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.resetModules();
});

describe("a project's Deploy", () => {
  it("makes each staged resource in its product and places it where its card was; a failure stays staged with the reason", async () => {
    const rolld = fakeRolld();
    // What its card says while its product's list is read again.
    const said = new Set<string | undefined>();
    // The card that waits knows which one it became before that one is on the canvas: never two of it.
    const became = new Set<string | undefined>();
    vi.stubGlobal("fetch", (...a: Parameters<typeof rolld.fetch>) => {
      if (/\/(canvas|resources\/redis\/.+)$/.test(String(a[0]))) became.add(workspaceState().staged.prj_a.find((s) => s.kind === "redis")?.ref);
      if (rolld.placed.length && String(a[0]).endsWith("/v1/redis/databases")) said.add(workspaceState().inventory.get("redis:rdb_1")?.stateLabel);
      return rolld.fetch(...a);
    });
    const { loadWorkspace, workspace, workspaceState } = await import("./workspace-store");
    await loadWorkspace();

    const cache = workspace.stage("prj_a", "redis", "shop-cache");
    const files = workspace.stage("prj_a", "bucket", "shop-files");
    expect([files.x, files.y]).not.toEqual([cache.x, cache.y]);
    await workspace.deploy("prj_a");

    expect(rolld.placed).toEqual([{ kind: "redis", ref: "rdb_1", x: cache.x, y: cache.y }]);
    const s = workspaceState();
    expect(s.projects[0].resources.map((r) => r.ref)).toEqual(["rdb_1"]);
    expect(s.inventory.get("redis:rdb_1")?.name).toBe("shop-cache");
    expect([...said]).toEqual(["Creating"]);
    expect([...became]).toEqual(["rdb_1"]);
    expect(s.staged.prj_a).toEqual([expect.objectContaining({ id: files.id, phase: "failed", error: "a bucket named shop-files exists" })]);
  });
});

describe("making something on a canvas", () => {
  it("takes the next name when somebody unseen has the one roll came up with", async () => {
    const rolld = fakeRolld();
    vi.stubGlobal("fetch", rolld.fetch);
    const { loadWorkspace, workspace, workspaceState } = await import("./workspace-store");
    await loadWorkspace();
    rolld.taken("shop-cache");
    const { id } = workspace.stage("prj_a", "redis", "shop-cache");
    expect((await workspace.deploy("prj_a")).made.get(id)).toBe("rdb_1");
    expect(rolld.redis.map((d) => d.name)).toEqual(["shop-cache-2"]);
    expect(workspaceState().staged.prj_a).toEqual([]);
  });

  it("finds what was made when the answer is lost, and makes no second one", async () => {
    const rolld = fakeRolld();
    vi.stubGlobal("fetch", rolld.fetch);
    const { loadWorkspace, workspace, workspaceState } = await import("./workspace-store");
    await loadWorkspace();
    rolld.lose();
    const { x, y } = workspace.stage("prj_a", "redis", "shop-cache");
    await workspace.deploy("prj_a");
    expect(rolld.redis).toHaveLength(1);
    expect(rolld.placed).toEqual([{ kind: "redis", ref: "rdb_1", x, y }]);
    expect(workspaceState().staged.prj_a).toEqual([]);
  });
});

describe("what's made in a project", () => {
  it("names the project to its product, whichever it is, so the project's people get in", async () => {
    const told: [string, string | null][] = [];
    vi.stubGlobal("fetch", async (input: string, init?: RequestInit) => {
      told.push([new URL(input).pathname, new Headers(init?.headers).get("x-roll-project")]);
      return new Response(JSON.stringify({ id: "new_1", name: "x" }), { status: 201, headers: { "content-type": "application/json" } });
    });
    const { CREATABLE } = await import("./workspace-resources");
    const { createResource } = await import("./make-resource");
    // An app says it in its body.
    const kinds = CREATABLE.filter((k) => k !== "service");
    for (const kind of kinds) await createResource(kind, "x", "prj_a");
    expect(told).toHaveLength(kinds.length);
    expect(told.filter(([, project]) => project !== "prj_a")).toEqual([]);
  });
});

describe("moving cards", () => {
  it("moves several in one write, and every one of them goes back when it's refused", async () => {
    const rolld = fakeRolld();
    vi.stubGlobal("fetch", rolld.fetch);
    rolld.placed.push({ kind: "redis", ref: "rdb_1", x: 10, y: 10 }, { kind: "redis", ref: "rdb_2", x: 500, y: 10 });
    const { loadWorkspace, workspace, workspaceState } = await import("./workspace-store");
    await loadWorkspace();
    const at = () => workspaceState().projects[0].resources.map((r) => [r.ref, r.x]);
    const moving = workspace.arrange("prj_a", { "redis:rdb_1": { x: 40, y: 10 }, "redis:rdb_2": { x: 600, y: 10 } });
    expect(at()).toEqual([["rdb_1", 40], ["rdb_2", 600]]);
    await moving;
    expect(rolld.fetch.mock.calls.filter(([, init]) => init?.method === "PATCH")).toHaveLength(1);
    rolld.refuse(true);
    await expect(workspace.arrange("prj_a", { "redis:rdb_1": { x: 90, y: 10 }, "redis:rdb_2": { x: 900, y: 10 }, secrets: { x: 5, y: 5 } })).rejects.toThrow("only look");
    expect(at()).toEqual([["rdb_1", 40], ["rdb_2", 600]]);
    expect(workspaceState().projects[0].secrets_at ?? null).toBeNull();
  });

  it("has a card where it was put from the first moment the page is read again, though the server hasn't heard of it; not a move that was refused, or a card somebody else moved since", async () => {
    const rolld = fakeRolld();
    const said = vi.fn();
    vi.doMock("./notice", () => ({ noticeFailed: said }));
    const tab = new Map<string, string>();
    vi.stubGlobal("sessionStorage", { getItem: (k: string) => tab.get(k) ?? null, setItem: (k: string, v: string) => void tab.set(k, v) });
    const card = { kind: "redis", ref: "rdb_1", x: 10, y: 10 };
    rolld.placed.push(card);
    const unheard = vi.fn((..._: unknown[]) => new Promise(() => {}));
    const page = async (hears = true) => {
      vi.resetModules();
      vi.stubGlobal("fetch", (url: string, init?: RequestInit) => (hears || init?.method !== "PATCH" ? rolld.fetch(url, init) : unheard(url)));
      const { loadWorkspace, readEarly, workspace, workspaceState } = await import("./workspace-store");
      readEarly("prj_a");
      await vi.waitFor(() => expect(workspaceState().early).toBeDefined());
      const early = workspaceState().early!.resources[0].x;
      await loadWorkspace();
      return { move: (x: number) => workspace.arrange("prj_a", { "redis:rdb_1": { x, y: 10 } }), at: () => [early, workspaceState().projects[0].resources[0].x] };
    };
    // Twice, and the server has heard of the first by the time the page is read again.
    const left = await page(false);
    void left.move(30);
    void left.move(40);
    await vi.waitFor(() => expect(unheard).toHaveBeenCalledTimes(2));
    card.x = 30;
    const next = await page();
    expect(next.at()).toEqual([40, 40]);
    await vi.waitFor(() => expect(card.x).toBe(40));
    rolld.refuse(true);
    await expect(next.move(90)).rejects.toThrow("only look");
    await new Promise((go) => setTimeout(go, 5));
    rolld.refuse(false);
    expect((await page()).at()).toEqual([40, 40]);
    // Somebody else's is where it stays.
    void (await page(false)).move(60);
    await vi.waitFor(() => expect(unheard).toHaveBeenCalledTimes(3));
    card.x = 500;
    expect((await page()).at()).toEqual([500, 500]);
    await new Promise((go) => setTimeout(go, 5));
    expect(card.x).toBe(500);
    // Refused only once the page is read again: back it goes, and that's said.
    void (await page(false)).move(60);
    await vi.waitFor(() => expect(unheard).toHaveBeenCalledTimes(4));
    expect(said).not.toHaveBeenCalled();
    rolld.refuse(true);
    const back = await page();
    await vi.waitFor(() => expect(said).toHaveBeenCalledWith("A card in shop is back where it was", expect.any(Error)));
    expect(back.at()[1]).toBe(500);
    vi.doUnmock("./notice");
  });

  it("sends a move though the page is left right after it, and a picture too large for that as always", async () => {
    const rolld = fakeRolld();
    vi.stubGlobal("fetch", rolld.fetch);
    rolld.placed.push({ kind: "redis", ref: "rdb_1", x: 10, y: 10 });
    const { loadWorkspace, workspace } = await import("./workspace-store");
    await loadWorkspace();
    await workspace.arrange("prj_a", { "redis:rdb_1": { x: 40, y: 10 } });
    await workspace.update("prj_a", { icon: { kind: "image", url: `data:image/png;base64,${"A".repeat(200_000)}` } }).catch(() => {});
    const outlasts = (path: string) => rolld.fetch.mock.calls.filter(([url, init]) => init?.method === "PATCH" && new URL(url).pathname === path).map(([, init]) => !!init?.keepalive);
    expect(outlasts("/v1/workspace/projects/prj_a/canvas")).toEqual([true]);
    expect(outlasts("/v1/workspace/projects/prj_a")).toEqual([false]);
    expect(rolld.fetch.mock.calls.some(([, init]) => init?.method === "GET" && init.keepalive)).toBe(false);
  });
});

describe("keeping up", () => {
  it("shows what was made elsewhere, and never puts a card back while its move is being written", async () => {
    const rolld = fakeRolld();
    vi.stubGlobal("fetch", rolld.fetch);
    const { keepUp, loadWorkspace, workspace, workspaceState } = await import("./workspace-store");
    await loadWorkspace();
    // The CLI makes a database and places it: the next read shows it.
    rolld.redis.push({ id: "rdb_9", name: "sessions" });
    rolld.placed.push({ kind: "redis", ref: "rdb_9", x: 10, y: 10 });
    await keepUp();
    expect(workspaceState().projects[0].resources.map((r) => [r.ref, r.x])).toEqual([["rdb_9", 10]]);
    expect(workspaceState().inventory.get("redis:rdb_9")?.name).toBe("sessions");
    // A read that started before the card moved answers with where it was: it's dropped.
    const release = rolld.hold();
    const read = keepUp();
    await workspace.place("prj_a", "redis", "rdb_9", 300, 10);
    release();
    await read;
    expect(workspaceState().projects[0].resources.map((r) => r.x)).toEqual([300]);
  });
});

describe("the live feed", () => {
  it("puts a resource made through the API on its canvas as it's written, without a poll, from the head read before the projects", async () => {
    const rolld = fakeRolld();
    vi.stubGlobal("fetch", rolld.fetch);
    rolld.redis.push({ id: "rdb_between", name: "between" });
    const { liveFeed, loadWorkspace, workspaceState, flushLive } = await import("./workspace-store");
    await loadWorkspace();
    liveFeed.follow();
    await vi.waitFor(() => expect(rolld.feed.controller).not.toBeNull());
    // The head was read before the projects: the stream starts there, and what was written in
    // between (not in the projects read) arrives on it. Read after, it would be lost.
    expect(rolld.feed.urls).toEqual(["http://127.0.0.1:7070/v1/workspace/feed?after=c7"]);
    await vi.waitFor(() => expect(workspaceState().projects[0].resources.map((r) => r.ref)).toEqual(["rdb_between"]));
    const reads = () => rolld.fetch.mock.calls.filter(([u]) => new URL(u).pathname === "/v1/workspace/projects").length;
    const before = reads();

    // A bot makes a cache through the API: rolld places it, and the feed says so.
    rolld.redis.push({ id: "rdb_9", name: "sessions" });
    rolld.feed.send("c9", { project: "prj_a", kind: "resource.placed", data: { kind: "redis", ref: "rdb_9", x: 40, y: 0, added_at: 5, moved: false, provisioning: null } });
    await vi.waitFor(() => expect(workspaceState().projects[0].resources.map((r) => r.ref)).toEqual(["rdb_between", "rdb_9"]));
    await flushLive();
    // With its product's view (read for it, so the card never shows as missing), arriving.
    expect(workspaceState().inventory.get("redis:rdb_9")?.name).toBe("sessions");
    expect(workspaceState().fresh?.has("redis:rdb_9")).toBe(true);
    expect(reads()).toBe(before);

    // Taken off elsewhere: gone here too.
    rolld.feed.send("c10", { project: "prj_a", kind: "resource.removed", data: { kind: "redis", ref: "rdb_9", reason: "removed" } });
    await vi.waitFor(() => expect(workspaceState().projects[0].resources.map((r) => r.ref)).toEqual(["rdb_between"]));
    liveFeed.stop();
  });

  it("goes on from where the feed was when the page's HTML asked, with projects and lists read after that", async () => {
    const rolld = fakeRolld();
    vi.stubGlobal("fetch", rolld.fetch);
    const { openAsks } = await import("./first-asks");
    const { askAhead } = await import("./roll-api");
    const { liveFeed, loadWorkspace, workspaceState } = await import("./workspace-store");
    askAhead(...openAsks);
    // A teammate's, while the page's code comes.
    rolld.redis.push({ id: "rdb_1", name: "sessions" });
    rolld.placed.push({ kind: "redis", ref: "rdb_1", x: 10, y: 10 });
    await loadWorkspace();
    expect(workspaceState().projects[0].resources.map((r) => r.ref)).toEqual(["rdb_1"]);
    liveFeed.follow();
    await vi.waitFor(() => expect(rolld.feed.urls).toEqual(["http://127.0.0.1:7070/v1/workspace/feed?after=c7"]));
    // A list asked for before the event doesn't have what the event is about.
    askAhead("/v1/redis/databases");
    await new Promise((go) => setTimeout(go));
    rolld.redis.push({ id: "rdb_9", name: "queue" });
    rolld.feed.send("c9", { project: "prj_a", kind: "resource.placed", data: { kind: "redis", ref: "rdb_9", x: 40, y: 0, added_at: 5, moved: false, provisioning: null } });
    await vi.waitFor(() => expect(workspaceState().inventory.get("redis:rdb_9")?.name).toBe("queue"));
    liveFeed.stop();
  });

  it("applies flushes in the order their events came, even when the first waits on a product's list", async () => {
    const rolld = fakeRolld();
    vi.stubGlobal("fetch", rolld.fetch);
    const { liveFeed, loadWorkspace, workspaceState } = await import("./workspace-store");
    await loadWorkspace();
    rolld.redis.push({ id: "rdb_s", name: "slow" });
    // Its view is read first (Redis's list held); the removal right after needs no read.
    const release = rolld.holdRedis();
    const first = liveFeed.push([{ cursor: "c8", project: "prj_a", at: 5, kind: "resource.placed", data: { actor: "usr_bot", kind: "redis", ref: "rdb_s", x: 0, y: 0, added_at: 5, moved: false, provisioning: null } }]);
    const second = liveFeed.push([{ cursor: "c9", project: "prj_a", at: 6, kind: "resource.removed", data: { actor: "usr_bot", kind: "redis", ref: "rdb_s", reason: "removed" } }]);
    release();
    await Promise.all([first, second]);
    expect(workspaceState().projects[0].resources).toEqual([]);
  });
});

describe("a list that doesn't answer", () => {
  it("holds nothing else up: its cards stand where they are and say nothing until it does", async () => {
    const rolld = fakeRolld();
    vi.stubGlobal("fetch", rolld.fetch);
    rolld.redis.push({ id: "rdb_1", name: "sessions" });
    rolld.placed.push({ kind: "redis", ref: "rdb_1", x: 10, y: 10 });
    const release = rolld.holdRedis();
    const { loadWorkspace, workspace, workspaceState } = await import("./workspace-store");
    const { missing } = await import("./workspace-resources");
    await loadWorkspace();
    const now = workspaceState();
    expect([now.status, now.projects[0].name, [...now.coming!]]).toEqual(["ready", "shop", ["redis"]]);
    const card = missing(now.projects[0].resources[0], now);
    expect([card.name, card.state, card.stateLabel]).toEqual(["Redis", "idle", ""]);
    // Put here meanwhile: a list that was asked for before doesn't have it, and doesn't take it away.
    workspace.added("prj_a", { ...card, ref: "rdb_2", name: "made since" }, 300, 10);
    // What it cost isn't asked before it either.
    const costs = () => rolld.fetch.mock.calls.filter(([url]) => url.includes("/rdb_1/usage")).length;
    await new Promise((go) => setTimeout(go, 80));
    expect(costs()).toBe(0);
    release();
    await vi.waitFor(() => expect(workspaceState().coming).toBeUndefined());
    expect(["redis:rdb_1", "redis:rdb_2"].map((key) => workspaceState().inventory.get(key)?.name)).toEqual(["sessions", "made since"]);
    expect(workspaceState().unread?.size).toBe(0);
    await vi.waitFor(() => expect(workspaceState().spend.has("redis:rdb_1")).toBe(true));
    expect(costs()).toBe(1);
  });

  it("is given up after a while: its cards say so, and it can be asked again", async () => {
    const rolld = fakeRolld();
    vi.stubGlobal("fetch", rolld.fetch);
    rolld.redis.push({ id: "rdb_1", name: "sessions" });
    rolld.placed.push({ kind: "redis", ref: "rdb_1", x: 10, y: 10 });
    const release = rolld.holdRedis();
    const { loadWorkspace, refreshInventory, workspaceState } = await import("./workspace-store");
    const { missing } = await import("./workspace-resources");
    vi.useFakeTimers();
    const loaded = loadWorkspace();
    await vi.advanceTimersByTimeAsync(14_000);
    await loaded;
    expect([...workspaceState().coming!]).toEqual(["redis"]);
    await vi.advanceTimersByTimeAsync(2_000);
    const now = workspaceState();
    expect([now.coming, [...now.unread!]]).toEqual([undefined, ["redis"]]);
    expect(missing(now.projects[0].resources[0], now).stateLabel).toBe("Not read");
    vi.useRealTimers();
    release();
    await refreshInventory();
    expect([workspaceState().inventory.get("redis:rdb_1")?.name, workspaceState().unread?.size]).toEqual(["sessions", 0]);
  });

  it("is admins-only when refused and keeps what it read when it fails: a card is never called deleted for it", async () => {
    const rolld = fakeRolld();
    vi.stubGlobal("fetch", rolld.fetch);
    rolld.redis.push({ id: "rdb_1", name: "sessions" });
    rolld.placed.push({ kind: "redis", ref: "rdb_1", x: 10, y: 10 });
    const { keepUp, loadWorkspace, workspaceState } = await import("./workspace-store");
    const { missing } = await import("./workspace-resources");
    const card = () => {
      const s = workspaceState();
      return s.inventory.get("redis:rdb_1") ?? missing({ kind: "redis", ref: "rdb_1" }, s);
    };
    await loadWorkspace();
    expect(card().name).toBe("sessions");
    // A blip: what was read stays.
    rolld.answer(500);
    await keepUp();
    expect([card().name, card().state]).toEqual(["sessions", "idle"]);
    // Refused: not the person's to see, never "missing".
    rolld.answer(403);
    await keepUp();
    expect([card().stateLabel, card().state]).toEqual(["Admins only", "closed"]);
  });
});
