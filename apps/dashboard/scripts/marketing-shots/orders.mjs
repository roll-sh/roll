// The proposal's first screen (components/marketing/home-next/): three things somebody asks a bot for,
// each built in the dashboard a step at a time, from an empty project to an address and then asleep.
// `shots.mjs orders` renders them all, `shots.mjs orders dark-shop` or `light-quiz-4` some.
import { liveOf, logOf, session, step, turn } from "../../src/test/bots.ts";
import { bots, msAgo, NOW, ORG } from "./account.mjs";
import { answerAda, SHOP } from "./fixtures.mjs";

const ok = (body) => ({ status: 200, body });
const MIN = 60;
/** The steps: at work on the first four, then online, then asleep. */
const [WRITE, CONNECT, TRY, DEPLOY, LIVE, ASLEEP] = [0, 1, 2, 3, 4, 5];

/**
 * What's asked for, who builds it and what it runs on. A card is `[kind, ref, x, y, from]`: `from` is
 * the step it's first there. `view` is where the canvas stands, the same through all of them.
 */
const ORDERS = {
  shop: {
    bot: "nova", name: "shop", icon: null,
    message: "Make me a shop for my lamps.",
    plan: ["Write the shop", "Add a database, search and photos", "Buy a lamp to try it", "Put it online"],
    steps: [["edit", "app/lamp/page.tsx"], ["edit", "roll.toml"], ["test", "pnpm test checkout"], ["command", "roll up"]],
    passed: "12 passed",
    reply: (url) => `**Your shop is open** at [${url.slice(8)}](${url}).\n\nI bought a lamp to check. The order is in Postgres, the cart is in Redis and the photos are in the photos bucket.`,
    cards: [["service", "svc_web", 300, 0, WRITE], ["postgres", "proj_main", 600, 0, CONNECT], ["redis", "rdb_cache", 600, 232, CONNECT], ["search", "sc_catalog", 0, 0, CONNECT], ["bucket", "assets", 0, 232, CONNECT]],
    names: { proj_main: "orders", rdb_cache: "carts", sc_catalog: "lamps", assets: "photos" },
    secrets: [300, 232],
    keys: 5,
    view: { x: -419, y: -170, k: 0.79 },
  },
  list: {
    bot: "pip", name: "bakery", icon: { kind: "emoji", emoji: "🥐", color: "amber" },
    message: "I’m opening a bakery. Make me a waiting list.",
    plan: ["Write the page", "Add somewhere to keep the names", "Put my own name on it", "Put it online"],
    steps: [["edit", "app/page.tsx"], ["edit", "roll.toml"], ["test", "pnpm test signup"], ["command", "roll up"]],
    passed: "5 passed",
    reply: (url) => `**Your list is open** at [${url.slice(8)}](${url}).\n\nI put my own name on it to check. The names are in Redis, and the mail key is in Secrets.`,
    cards: [["service", "svc_web", 0, 116, WRITE], ["redis", "rdb_cache", 330, 0, CONNECT]],
    names: { rdb_cache: "names" },
    secrets: [330, 232],
    keys: 3,
    view: { x: -361, y: -215, k: 1 },
  },
  quiz: {
    bot: "kit", name: "quiz", icon: { kind: "emoji", emoji: "🎲", color: "violet" },
    message: "Make a quiz for Friday night, with live scores.",
    plan: ["Write the quiz", "Add the live scores", "Play a round", "Put it online"],
    steps: [["edit", "app/round.tsx"], ["edit", "roll.toml"], ["test", "pnpm test round"], ["command", "roll up"]],
    passed: "9 passed",
    reply: (url) => `**Your quiz is ready** at [${url.slice(8)}](${url}).\n\nI played a round against myself to check. The scores are in Redis, and everybody sees them change.`,
    cards: [["service", "svc_web", 0, 0, WRITE], ["service", "svc_api", 0, 232, CONNECT], ["redis", "rdb_cache", 330, 232, CONNECT]],
    names: { svc_api: "live", rdb_cache: "scores" },
    secrets: [330, 0],
    keys: 2,
    view: { x: -361, y: -215, k: 1 },
  },
};
const ENDS = [6 * MIN, 9 * MIN, 12 * MIN, 14 * MIN];

function teammate(order, at) {
  const done = at >= LIVE;
  const display = done ? "done" : "working";
  const start = NOW - (done ? ENDS[3] : at ? ENDS[at - 1] + 40 : 95);
  const { bot, message, steps: work, plan: texts, passed } = order;
  const plan = texts.map((text, i) => ({ text, status: i < at ? "completed" : i === at ? "in_progress" : "pending" }));
  const steps = work.slice(0, at + 1).map(([kind, arg], i) => step({
    id: `st_${i}`, kind, arg, status: i === at ? "running" : "done", started_at: start + (ENDS[i - 1] ?? 0) + 4,
    ended_at: i === at ? null : start + ENDS[i], result: i === TRY && i < at ? passed : null,
  }));
  const said = done ? order.reply(order.url) : null;
  const summary = { id: "bss_1", display, active: !done, updated_at: NOW, last: { text: said ?? message, at: NOW, from: done ? "bot" : "me", by: null }, unread: 0 };
  const chat = {
    ...session({
      handle: bot, owner: "acme", bot: `bot_${bot}`, display, summary,
      subject: { kind: "chat", id: null, title: "Chat", repo: null, number: null },
      turns: [turn({ origin: "chat", message, reply: said, state: done ? "done" : "running", created_at: start, started_at: start, ended_at: done ? NOW : null })],
      live: done ? null : liveOf(steps.at(-1), plan), logs: [logOf(steps, { plan, activity_at: NOW })],
      created_at: start, updated_at: NOW,
    }),
    older: null, fresh: [], read_at: NOW,
  };
  const all = bots().map((b) => b.handle === bot ? { ...b, display, busy: Number(!done), role: "Builds and deploys apps", chat: summary } : { ...b, display: "done", busy: 0, chat: null });
  return { all, chat };
}

const LISTS = { "/v1/projects": "postgres", "/v1/redis/databases": "redis", "/v1/streams": "stream", "/v1/storage/buckets": "bucket", "/v1/search/clusters": "search" };
const REF = { bucket: "name" };

function answerOrder(order, at, method, request, headers, body) {
  const path = request.pathname;
  const cards = order.cards.filter(([, , , , from]) => at >= from);
  const has = (ref) => cards.some((c) => c[1] === ref);
  if (path.endsWith("/sessions") || path.endsWith("/schedules")) return ok([]);
  if (path.endsWith("/events") || path.endsWith("/changes")) return { status: 200, sse: "" };
  if (path.startsWith("/v1/code/agents/acme/bots")) {
    const { all, chat } = teammate(order, at);
    if (path.endsWith("/bots")) return ok(all);
    if (path.endsWith(`/${order.bot}`)) return ok(all.find((b) => b.handle === order.bot));
    if (path.endsWith("/chat")) return ok(chat);
    if (path.endsWith("/read")) return ok(null);
  }
  // Nothing has been said between them yet.
  if (path.endsWith("/traffic")) return ok({ counted: false, since: 0, until: 0, edges: [] });
  // A bucket goes by its name, and the fixtures' is called assets.
  const theirs = new URL(request.href.replace(/(buckets\/)[^/?]+/, "$1assets"));
  const hit = answerAda(method, theirs, headers, body);
  if (!hit?.body || hit.status !== 200) return hit;
  const data = structuredClone(hit.body);
  if (path === "/v1/info") data.products.push("secrets", "agents");
  // None of it cost anything before today.
  if (path === "/v1/workspace/spend") data.rows = [];
  if (path === "/v1/workspace/projects" || path === `/v1/workspace/projects/${SHOP}`) {
    const p = Array.isArray(data) ? data[0] : data;
    Object.assign(p, { name: order.name, description: "", secrets_at: { x: order.secrets[0], y: order.secrets[1] } });
    if (order.icon) p.icon = order.icon;
    p.resources = cards.map(([kind, ref, x, y]) => ({ kind, ref: order.names[ref] && kind === "bucket" ? order.names[ref] : ref, x, y, added_at: NOW - 90 }));
    if (Array.isArray(data) && order.name !== "shop") data.splice(1, 0, { ...structuredClone(hit.body[0]), id: "prj_lamps", resources: [], description: "" });
  }
  if (path === "/v1/apps" || path === "/v1/apps/services" || /^\/v1\/apps\/services\/[^/]+$/.test(path)) {
    const all = Array.isArray(data) ? data : data.services ?? [data];
    for (const s of all) {
      s.name = order.names[s.id] ?? s.name;
      s.source.repo = `acme/${order.name}`;
      const others = s.id === "svc_web" ? cards.filter((c) => c[1] !== "svc_web") : cards.filter((c) => c[0] === "redis");
      s.links = others.filter(([kind]) => s.id !== "svc_web" || order.name !== "quiz" || kind === "service").map(([kind, ref]) => ({ kind, ref: kind === "bucket" ? order.names[ref] : ref }));
      const env = s.environments[0];
      env.url = at < LIVE ? null : s.id === "svc_web" ? order.url : order.url.replace("web-", `${s.name}-`);
      if (at < DEPLOY) Object.assign(env, { state: "none", latest: null, active: null });
      else if (at === DEPLOY) Object.assign(env, { state: "none", latest: { ...env.latest, status: "building" }, active: null });
      else {
        const when = { created_at: msAgo(50), message: order.plan[0], actor: `token:${order.bot}`, trigger: "manual" };
        Object.assign(env.latest, when);
        Object.assign(env.active, when);
        if (at === ASLEEP) env.state = "suspended";
      }
    }
    if (Array.isArray(data)) return ok(data.filter((s) => has(s.id)));
    if (data.services) data.services = data.services.filter((s) => has(s.id));
  }
  if (path === `/v1/secrets/projects/${SHOP}`) data.environments.forEach((e, i) => { e.secrets = [order.keys - 1, order.keys - 1, order.keys][i]; });
  const kind = LISTS[path];
  if (kind) {
    const [one] = data;
    const ref = one?.[REF[kind] ?? "id"];
    if (!one || !has(ref)) return ok([]);
    one.name = order.names[ref];
    if (kind === "redis") Object.assign(one, { host: `${one.name}.redis.roll.sh`, status: { ...one.status, state: at === ASLEEP ? "idle" : "active", used_memory: 1_400_000, keys: at < LIVE ? 0 : 214 } });
    if (kind === "postgres") {
      one.branches = one.branches.slice(0, 1);
      one.branches[0].storage_bytes = 31_000_000;
      if (at === CONNECT) one.branches[0].endpoint.state = "starting";
      if (at === ASLEEP) Object.assign(one.branches[0].endpoint, { state: "suspended", cu: 0, connections: 0 });
    }
    if (kind === "bucket") Object.assign(one, { url: `https://${one.name}.s3.roll.sh`, objects: 48, bytes: 96_000_000, versions: 48, version_bytes: 0, trash_bytes: 0 });
    if (kind === "search") {
      Object.assign(one, { host: `${one.name}.search.roll.sh`, url: `https://${one.name}.search.roll.sh`, indices: 1, docs: 48, stored_bytes: 1_200_000, own_bytes: 1_200_000, status: at === ASLEEP ? { state: "asleep" } : { state: "loaded", in_flight: 0 } });
    }
  }
  return ok(data);
}

const prepare = ({ bot, view, project }) => {
  localStorage.setItem("roll.teammate.width", "390");
  localStorage.setItem(`roll.canvas.${project}.view`, JSON.stringify(view));
  sessionStorage.setItem("roll.teammate", JSON.stringify({ open: true, view: { kind: "bot", owner: "acme", handle: bot } }));
};

export const orderShots = Object.entries(ORDERS).flatMap(([key, order]) => {
  order.url = `https://web-${order.name}.up.roll.site`;
  const name = order.bot[0].toUpperCase() + order.bot.slice(1);
  return ["dark", "light"].flatMap((scheme) => Array.from({ length: 6 }, (_, at) => ({
    name: `next/${scheme}-${key}-${at}`,
    scheme,
    path: `/dashboard/projects/${SHOP}`,
    viewport: { width: 1512, height: 756 },
    scale: 2,
    init: prepare,
    arg: { bot: order.bot, view: order.view, project: SHOP },
    answer: answerOrder.bind(null, order, at),
    before: async (page) => {
      await page.getByRole("region", { name: `Conversation with ${name}` }).waitFor();
      // Over nothing: the logo comes apart into dots when the pointer is near.
      await page.mouse.move(676, 690);
      await page.waitForTimeout(600);
    },
  })));
});
