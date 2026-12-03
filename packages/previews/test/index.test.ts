import { strict as assert } from "node:assert";
import { createServer, type IncomingMessage } from "node:http";
import { test } from "node:test";
import { BYPASS_HEADER, OIDC_HEADER, bypass, bypassHeaders, snapshot, type PageLike, type RouteLike } from "../src/index.js";

/** A preview's host that keeps what it was sent. */
async function preview(status = 201) {
  const got: { url: string; headers: IncomingMessage["headers"]; body: Buffer }[] = [];
  const server = createServer((req, res) => {
    const chunks: Buffer[] = [];
    req.on("data", (c: Buffer) => chunks.push(c));
    req.on("end", () => {
      got.push({ url: req.url ?? "", headers: req.headers, body: Buffer.concat(chunks) });
      res.writeHead(status, { "content-type": "application/json" });
      res.end(JSON.stringify({ page: "snap:checkout", head: "cs_1" }));
    });
  });
  await new Promise<void>((ok) => server.listen(0, "127.0.0.1", ok));
  const port = (server.address() as { port: number }).port;
  return { base: `http://127.0.0.1:${port}`, got, close: () => server.close() };
}

test("a snapshot is the page's picture, sent with the secret and its head to its own origin", async () => {
  const p = await preview();
  const png = new Uint8Array([0x89, 0x50, 0x4e, 0x47]);
  const page: PageLike = { url: () => `${p.base}/cart?x=1`, route: async () => {}, screenshot: async (o) => (assert.deepEqual(o, { fullPage: true, animations: "disabled" }), png) };
  const made = await snapshot(page, "checkout/empty", { secret: "rpb_s", head: "abc123" });
  p.close();
  assert.deepEqual(made, { page: "snap:checkout", head: "cs_1" });
  assert.equal(p.got[0].url, "/__roll/snapshot?name=checkout%2Fempty&head=abc123");
  assert.equal(p.got[0].headers[BYPASS_HEADER], "rpb_s");
  assert.deepEqual([...p.got[0].body], [...png]);
});

test("on a pull_request workflow the head is the pull request's, not GitHub's merge commit", async () => {
  const { mkdtemp, writeFile } = await import("node:fs/promises");
  const event = `${await mkdtemp("/tmp/roll-previews-")}/event.json`;
  const head = "a".repeat(40);
  await writeFile(event, JSON.stringify({ pull_request: { head: { sha: head } } }));
  Object.assign(process.env, { GITHUB_EVENT_NAME: "pull_request", GITHUB_EVENT_PATH: event, GITHUB_SHA: "b".repeat(40) });
  const p = await preview();
  const page: PageLike = { url: () => p.base, route: async () => {}, screenshot: async () => new Uint8Array([1]) };
  await snapshot(page, "x", { secret: "rpb_s" });
  p.close();
  for (const k of ["GITHUB_EVENT_NAME", "GITHUB_EVENT_PATH", "GITHUB_SHA"]) delete process.env[k];
  assert.equal(new URL(p.got[0].url, p.base).searchParams.get("head"), head);
});

test("a refused snapshot fails the test, saying why", async () => {
  const p = await preview(409);
  const page: PageLike = { url: () => p.base, route: async () => {}, screenshot: async () => new Uint8Array([1]) };
  await assert.rejects(snapshot(page, "x", { secret: "rpb_s" }), /409/);
  p.close();
});

test("the bypass is set on the preview's own origin only, keeping the request's headers", async () => {
  let pattern = "";
  let handler: ((r: RouteLike) => Promise<void> | void) | undefined;
  const page: PageLike = { url: () => "", route: async (u, h) => { pattern = u; handler = h; }, screenshot: async () => new Uint8Array() };
  await bypass(page, "https://web-pr7.preview.roll.site/cart", "rpb_s");
  assert.equal(pattern, "https://web-pr7.preview.roll.site/**");
  let sent: Record<string, string> = {};
  await handler!({ request: () => ({ headers: () => ({ accept: "text/html" }) }), continue: async (o) => { sent = o.headers; } });
  assert.deepEqual(sent, { accept: "text/html", [BYPASS_HEADER]: "rpb_s" });
  await assert.rejects(bypass(page, "https://x.test", ""), /no secret/);
});

test("in GitHub Actions the job's OIDC token is asked for its audience, kept, asked again a minute before it expires, and never logged", async () => {
  // GitHub's token endpoint: each answer a new token that lasts an hour.
  const asked: { audience: string | null; auth: string | undefined }[] = [];
  const token = (n: number) => `h.${Buffer.from(JSON.stringify({ exp: Math.floor(Date.now() / 1000) + 3600, n })).toString("base64url")}.sig`;
  const server = createServer((req, res) => {
    asked.push({ audience: new URL(req.url ?? "", "http://x").searchParams.get("audience"), auth: req.headers.authorization });
    if (req.headers.authorization !== "bearer gh-request") return void res.writeHead(403).end("no");
    res.writeHead(200, { "content-type": "application/json" }).end(JSON.stringify({ value: token(asked.length) }));
  });
  await new Promise<void>((ok) => server.listen(0, "127.0.0.1", ok));
  const url = `http://127.0.0.1:${(server.address() as { port: number }).port}/token?api-version=2.0`;
  Object.assign(process.env, { ACTIONS_ID_TOKEN_REQUEST_URL: url, ACTIONS_ID_TOKEN_REQUEST_TOKEN: "gh-request" });
  const said: string[] = [];
  const methods = ["log", "info", "warn", "error", "debug"] as const;
  const kept = methods.map((m) => console[m]);
  for (const m of methods) console[m] = (...a: unknown[]) => void said.push(a.map(String).join(" "));
  const realNow = Date.now;
  try {
    const first = (await bypassHeaders({ oidc: true }))[OIDC_HEADER];
    // A page's requests to the preview's origin carry it, from the same one ask.
    let handler: ((r: RouteLike) => Promise<void> | void) | undefined;
    const page: PageLike = { url: () => "", route: async (_u, h) => { handler = h; }, screenshot: async () => new Uint8Array() };
    await bypass(page, "https://web-pr7.preview.roll.site", { oidc: true });
    let sent: Record<string, string> = {};
    await handler!({ request: () => ({ headers: () => ({}) }), continue: async (o) => { sent = o.headers; } });
    assert.equal(sent[OIDC_HEADER], first);
    assert.equal(sent[BYPASS_HEADER], undefined);
    assert.deepEqual(asked, [{ audience: "roll-previews", auth: "bearer gh-request" }]);
    // 59 minutes on: within a minute of its exp, so asked again.
    Date.now = () => realNow() + 3541_000;
    const second = (await bypassHeaders({ oidc: true }))[OIDC_HEADER];
    assert.equal(asked.length, 2);
    assert.notEqual(second, first);
    // Another audience is another token; a refusal says GitHub's status, nothing it was sent.
    process.env.ACTIONS_ID_TOKEN_REQUEST_TOKEN = "gh-wrong";
    await assert.rejects(bypassHeaders({ oidc: true, audience: "other" }), (e: Error) => /403/.test(e.message) && !e.message.includes("gh-wrong"));
    assert.equal(asked[2].audience, "other");
    for (const t of [first, second, "gh-request", "gh-wrong"]) assert.ok(!said.some((l) => l.includes(t)), "a token was logged");
  } finally {
    Date.now = realNow;
    methods.forEach((m, i) => (console[m] = kept[i]));
    delete process.env.ACTIONS_ID_TOKEN_REQUEST_URL;
    delete process.env.ACTIONS_ID_TOKEN_REQUEST_TOKEN;
    server.close();
  }
});
