// One bot bringing acme/shop online, using the dashboard's test records and the tour's project.
import { liveOf, logOf, publicBot, session, step, turn } from "../../src/test/bots.ts";
import { answer, SHOP } from "./fixtures.mjs";

const work = [
  ["Clone acme/shop in a sandbox", "command", "roll clone acme/shop", 6],
  ["Connect Postgres, Redis and storage", "edit", "roll.toml", 19],
  ["Run the checkout tests", "test", "pnpm test checkout", 30],
  ["Deploy the storefront", "command", "roll up", 46],
  ["Verify a live order", "test", "pnpm test:smoke", 72],
];
const ok = (body) => ({ status: 200, body });
const url = "https://web-shop.up.roll.site";
const products = ["apps", "storage", "postgres", "redis", "secrets"];

function teammate(at, now) {
  const done = at >= work.length;
  const display = done ? "done" : "working";
  const elapsed = work[at]?.[3] ?? 81;
  const start = now - elapsed;
  const message = "Ship acme/shop. Use Postgres for orders, Redis for carts and S3 for product photos.";
  const reply = done ? `**Your shop is live.** I placed a test order at [web-shop.up.roll.site](${url}).\n\nThe cart is in Redis, the order is in Postgres and the product photos are in the assets bucket.` : null;
  const plan = work.map(([text], i) => ({ text, status: i < at ? "completed" : i === at ? "in_progress" : "pending" }));
  const steps = work.slice(0, at + 1).map(([, kind, arg, t], i) => step({
    id: `st_${i}`, kind, arg, status: i === at ? "running" : "done", started_at: start + t - 3,
    ended_at: i === at ? null : start + t, result: i === 2 && i < at ? "12 passed" : null,
  }));
  const summary = { id: "bss_1", display, active: !done, updated_at: now, last: { text: done ? "Your shop is live." : message, at: now, from: done ? "bot" : "me", by: null }, unread: 0 };
  const chat = {
    ...session({
      handle: "nova", owner: "ada", bot: "bot_nova", display, summary,
      subject: { kind: "chat", id: null, title: "Chat", repo: null, number: null },
      turns: [turn({ origin: "chat", message, reply, state: done ? "done" : "running", created_at: start, started_at: start, ended_at: done ? now : null })],
      live: done ? null : liveOf(steps.at(-1), plan), logs: [logOf(steps, { plan, activity_at: now })],
      created_at: start, updated_at: now,
    }),
    older: null, fresh: [], read_at: now,
  };
  const bots = [
    ["Nova", "screen", "blue", "Builds and deploys apps"],
    ["Pip", "sprout", "teal", "Looks after the database"],
    ["Kit", "lynx", "violet", "Tests the storefront"],
  ].map(([name, face, color, role], i) => {
    const handle = name.toLowerCase();
    return {
      ...publicBot({
        id: `bot_${handle}`, handle, owner: "ada", display_name: name, role,
        avatar: { kind: "generated", seed: `shape_${face}_dot`, color },
        display: i ? "done" : display, home: { kind: "sandbox", size: "standard", id: "sbx_" + handle, label: "Standard sandbox" },
      }),
      state: "active", visibility: "members", estop: false, credential: "inherit", teammates: "ask_owner",
      access_mode: "full", allow: [], updated_at: now - i * 120, home_online: true,
      waiting: null, reports_to: null, team: [], budget: { monthly_usd: null, session_usd: null, turn_minutes: 60 },
      platform: { enabled: true, products: null, projects: null, available: products, reaches: products },
      busy: !i && !done ? 1 : 0, chat: i ? null : summary,
    };
  });
  return { bots, chat };
}

export function deployment(at, method, request, headers, body) {
  const path = request.pathname;
  const now = Math.floor(Date.now() / 1000);
  if (path === "/v1/accounts/session") return ok({
    status: "signed_in", csrf: "demo",
    user: { id: "usr_ada", handle: "ada", name: "Ada", email: "ada@example.test", admin: false, disabled: false, identities: [], totp: true, created_at: now - 86400 },
    session: { id: "ses_1", created_at: now - 60, seen_at: now, expires_at: now + 86400, current: true, user_agent: "" },
  });
  if (path === "/v1/orgs" || path === "/v1/code/bots/inbox" || path.endsWith("/sessions") || path.endsWith("/schedules")) return ok([]);
  if (path.endsWith("/events") || path.endsWith("/changes")) return { status: 200, sse: "" };
  if (path.startsWith("/v1/code/agents/ada/bots")) {
    const { bots, chat } = teammate(at, now);
    if (path.endsWith("/bots")) return ok(bots);
    if (path.endsWith("/nova")) return ok(bots[0]);
    if (path.endsWith("/chat")) return ok(chat);
    if (path.endsWith("/read")) return ok(null);
  }
  const hit = answer(method, request, headers, body);
  if (!hit?.body || hit.status !== 200) return hit;
  const data = structuredClone(hit.body);
  if (path === "/v1/code") data.auth = { required: true, operator: false, caller: { kind: "owner", owner: "ada" } };
  if (path === "/v1/info") data.products.push("secrets", "agents");
  if (path === "/v1/workspace/projects" || path === "/v1/workspace/projects/" + SHOP) {
    const shop = Array.isArray(data) ? data[0] : data;
    shop.description = "";
    shop.resources = [
      ["stream", "st_orders", 0, 0],
      ["bucket", "assets", 0, 244],
      ["service", "svc_web", 300, 122],
      ["postgres", "proj_main", 600, 0],
      ["redis", "rdb_cache", 600, 244],
    ].map(([kind, ref, x, y]) => ({ kind, ref, x, y, added_at: now - 90 }));
  }
  if (path === "/v1/apps" || path === "/v1/apps/services" || path === "/v1/apps/services/svc_web") {
    const web = Array.isArray(data) ? data[0] : data.services?.[0] ?? data;
    web.links = [{ kind: "stream", ref: "st_orders" }, { kind: "bucket", ref: "assets" }, { kind: "postgres", ref: "proj_main" }, { kind: "redis", ref: "rdb_cache" }];
    const env = web.environments[0];
    env.url = url;
    if (at === 0) web.links = [];
    if (at < 3) Object.assign(env, { state: "none", latest: null, active: null });
    else if (at === 3) Object.assign(env, { state: "none", latest: { ...env.latest, status: "building" }, active: null });
    else if (at === 6) env.state = "suspended";
  }
  if (path === "/v1/apps/services/svc_web/environments/production") {
    data.url = url;
    data.domains = [{ ...data.domains[1], hostname: new URL(url).hostname }];
  }
  if (path.endsWith("/deploys") || path.endsWith("/deploys/dep_a41c9")) {
    const current = Array.isArray(data) ? data[0] : data;
    const created = (now - 50) * 1000;
    Object.assign(current, { message: "Launch the storefront", actor: "nova", trigger: "manual", created_at: created, started_at: created + 1000, finished_at: created + current.ready_ms });
    if (current.steps) current.steps.forEach((s, i) => { s.at = created + [1000, 35200, 41200][i]; });
    if (Array.isArray(data)) data.splice(1);
  }
  if (path.endsWith("/commits")) return ok({ since: null, commits: [], complete: true });
  if (path.endsWith("/logs")) {
    const first = data[0].t;
    data.forEach((line) => {
      line.t += (now - 49) * 1000 - first;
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
export function prepareDeployment() {
  localStorage.setItem("roll.teammate.width", "390");
  localStorage.setItem("roll.workspace.secrets-card", JSON.stringify({ prj_shop: { x: 300, y: 346 } }));
  sessionStorage.setItem("roll.teammate", JSON.stringify({ open: true, view: { kind: "bot", owner: "ada", handle: "nova" } }));
}

export const deploymentShots = ["dark", "light"].flatMap((scheme) => Array.from({ length: 7 }, (_, at) => ({
  name: `deploy/${scheme}-${at}`,
  scheme,
  path: at === 4 ? "/dashboard/open/service/svc_web" : `/dashboard/projects/${SHOP}`,
  viewport: { width: 1512, height: 756 },
  scale: 2,
  init: prepareDeployment,
  answer: deployment.bind(null, at),
  before: async (page) => {
    await page.getByRole("region", { name: "Conversation with Nova" }).waitFor();
    if (at === 4) {
      await page.getByText("Build steps", { exact: true }).click();
    } else {
      await page.getByRole("button", { name: "Fit the canvas" }).click();
      await page.waitForTimeout(350);
      await page.getByTitle("Back to 100%").click();
    }
    await page.mouse.move(0, 0);
    await page.waitForTimeout(600);
  },
})));
