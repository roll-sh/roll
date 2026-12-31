// One bot bringing acme/shop online, using the dashboard's test records and the tour's project.
import { liveOf, logOf, publicBot, session, step, turn } from "../../src/test/bots.ts";
import { bots, msAgo, NOW } from "./account.mjs";
import { answerAda, SHOP } from "./fixtures.mjs";

const work = [
  ["Clone acme/shop in a sandbox", "command", "roll clone acme/shop", 6],
  ["Connect Postgres, Redis and storage", "edit", "roll.toml", 19],
  ["Run the checkout tests", "test", "pnpm test checkout", 30],
  ["Deploy the storefront", "command", "roll up", 46],
  ["Verify a live order", "test", "pnpm test:smoke", 72],
];
const ok = (body) => ({ status: 200, body });
const url = "https://web-shop.up.roll.site";

const created = msAgo(50);
const launched = { message: "Launch the storefront", actor: "token:Nova", trigger: "manual", created_at: created, started_at: created + 1000 };

/** Nova's chat with Ada at a step of the way, and Acme's bots as they are then. */
function teammate(at) {
  const done = at >= work.length;
  const display = done ? "done" : "working";
  const start = NOW - (work[at]?.[3] ?? 81);
  const message = "Ship acme/shop. Use Postgres for orders, Redis for carts and S3 for product photos.";
  const reply = done ? `**Your shop is live.** I placed a test order at [web-shop.up.roll.site](${url}).\n\nThe cart is in Redis, the order is in Postgres and the product photos are in the assets bucket.` : null;
  const plan = work.map(([text], i) => ({ text, status: i < at ? "completed" : i === at ? "in_progress" : "pending" }));
  const steps = work.slice(0, at + 1).map(([, kind, arg, t], i) => step({
    id: `st_${i}`, kind, arg, status: i === at ? "running" : "done", started_at: start + t - 3,
    ended_at: i === at ? null : start + t, result: i === 2 && i < at ? "12 passed" : null,
  }));
  const summary = { id: "bss_1", display, active: !done, updated_at: NOW, last: { text: done ? "Your shop is live." : message, at: NOW, from: done ? "bot" : "me", by: null }, unread: 0 };
  const chat = {
    ...session({
      handle: "nova", owner: "acme", bot: "bot_nova", display, summary,
      subject: { kind: "chat", id: null, title: "Chat", repo: null, number: null },
      turns: [turn({ origin: "chat", message, reply, state: done ? "done" : "running", created_at: start, started_at: start, ended_at: done ? NOW : null })],
      live: done ? null : liveOf(steps.at(-1), plan), logs: [logOf(steps, { plan, activity_at: NOW })],
      created_at: start, updated_at: NOW,
    }),
    older: null, fresh: [], read_at: NOW,
  };
  return { bots: bots(!done, summary), chat };
}

export function deployment(at, method, request, headers, body) {
  const path = request.pathname;
  if (path.endsWith("/sessions") || path.endsWith("/schedules")) return ok([]);
  if (path.endsWith("/events") || path.endsWith("/changes")) return { status: 200, sse: "" };
  if (path.startsWith("/v1/code/agents/acme/bots")) {
    const { bots: all, chat } = teammate(at);
    if (path.endsWith("/bots")) return ok(all);
    if (path.endsWith("/nova")) return ok(all[0]);
    if (path.endsWith("/chat")) return ok(chat);
    if (path.endsWith("/read")) return ok(null);
  }
  const hit = answerAda(method, request, headers, body);
  if (!hit?.body || hit.status !== 200) return hit;
  const data = structuredClone(hit.body);
  if (path === "/v1/info") data.products.push("secrets", "agents");
  // The storefront cost nothing before today.
  if (path === "/v1/workspace/spend") data.rows = data.rows.filter((r) => r.ref !== "svc_web");
  if (path === "/v1/workspace/projects" || path === "/v1/workspace/projects/" + SHOP) {
    const shop = Array.isArray(data) ? data[0] : data;
    shop.description = "";
    shop.resources = [
      ["stream", "st_orders", 0, 0],
      ["bucket", "assets", 0, 232],
      ["service", "svc_web", 300, 0],
      ["postgres", "proj_main", 600, 0],
      ["redis", "rdb_cache", 600, 232],
    ].map(([kind, ref, x, y]) => ({ kind, ref, x, y, added_at: NOW - 90 }));
    shop.secrets_at = { x: 300, y: 232 };
  }
  if (path === "/v1/apps" || path === "/v1/apps/services" || path === "/v1/apps/services/svc_web") {
    const web = Array.isArray(data) ? data[0] : data.services?.[0] ?? data;
    web.links = [{ kind: "stream", ref: "st_orders" }, { kind: "bucket", ref: "assets" }, { kind: "postgres", ref: "proj_main" }, { kind: "redis", ref: "rdb_cache" }];
    const env = web.environments[0];
    env.url = at < 3 ? null : url;
    if (at === 0) web.links = [];
    if (at < 3) Object.assign(env, { state: "none", latest: null, active: null });
    else if (at === 3) Object.assign(env, { state: "none", latest: { ...env.latest, status: "building" }, active: null });
    else if (at === 6) env.state = "suspended";
    if (at > 3) Object.assign(env.latest, launched);
    if (at > 3 && env.active) Object.assign(env.active, launched);
  }
  if (path === "/v1/apps/services/svc_web/environments/production") {
    data.url = url;
    data.domains = [{ ...data.domains[1], hostname: new URL(url).hostname }];
  }
  if (path.endsWith("/deploys") || path.endsWith("/deploys/dep_a41c9")) {
    const current = Array.isArray(data) ? data[0] : data;
    Object.assign(current, launched, { finished_at: created + current.ready_ms });
    if (current.steps) current.steps.forEach((s, i) => { s.at = created + [1000, 35200, 41200][i]; });
    if (Array.isArray(data)) data.splice(1);
  }
  if (path.endsWith("/commits")) return ok({ since: null, commits: [], complete: true });
  if (path.endsWith("/logs")) {
    const first = data[0].t;
    data.forEach((line) => {
      line.t += (NOW - 49) * 1000 - first;
      line.text = line.text.replace("https://shop.acme.com", url).replace("checkout: one-tap Apple Pay on mobile", "Launch the storefront");
    });
  }
  if (path === "/v1/redis/databases") data[0].status.state = at === 6 ? "idle" : "active";
  if (path === "/v1/projects") {
    data[0].branches = data[0].branches.slice(0, 1);
    if (at === 1) data[0].branches[0].endpoint.state = "starting";
    if (at === 6) Object.assign(data[0].branches[0].endpoint, { state: "suspended", cu: 0, connections: 0 });
  }
  return ok(data);
}

/** These are the dashboard's own saved panel and canvas preferences. */
function prepareDeployment() {
  localStorage.setItem("roll.teammate.width", "390");
  sessionStorage.setItem("roll.teammate", JSON.stringify({ open: true, view: { kind: "bot", owner: "acme", handle: "nova" } }));
}

export const deploymentShots = ["dark", "light"].flatMap((scheme) => Array.from({ length: 7 }, (_, at) => ({
  name: `deploy/${scheme}-${at}`,
  scheme,
  path: at === 4 ? `/dashboard/projects/${SHOP}?card=service:svc_web&place=deployments&item=dep_a41c9` : `/dashboard/projects/${SHOP}`,
  viewport: { width: 1512, height: 756 },
  scale: 2,
  init: prepareDeployment,
  answer: deployment.bind(null, at),
  before: async (page) => {
    await page.getByRole("region", { name: "Conversation with Nova" }).waitFor();
    if (at === 4) await page.getByRole("button", { name: /^Steps of the build/ }).click();
    else await page.getByRole("button", { name: "Fit", exact: true }).click();
    // Over nothing: the logo comes apart into dots when the pointer is near.
    await page.mouse.move(676, 640);
    await page.waitForTimeout(600);
  },
})));
