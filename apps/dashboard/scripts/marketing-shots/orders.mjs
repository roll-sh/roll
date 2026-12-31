// The proposal's first screen (components/marketing/home-next/): three things somebody asks a bot for,
// each built in the dashboard a step at a time, from an empty project to an address and then asleep.
// `shots.mjs orders` renders them all, `shots.mjs orders dark-shop` or `light-quiz-4` some.
import { ASLEEP, chatAt, CONNECT, DEPLOY, elapsed, FRAME, holdsAt, LIVE, STORIES } from "../../src/components/marketing/live-canvas/story.ts";
import { bots, msAgo, NOW } from "./account.mjs";
import { answerAda, SHOP } from "./fixtures.mjs";

const ok = (body) => ({ status: 200, body });

/** The bot's chat at a step, and Acme's bots as they are then. */
function teammate(story, at) {
  const chat = chatAt(story, at, NOW, { took: elapsed(at, 1) });
  const all = bots().map((b) => b.handle === story.bot ? { ...b, display: chat.display, busy: Number(at < LIVE), role: "Builds and deploys apps", chat: chat.summary } : { ...b, display: "done", busy: 0, chat: null });
  return { all, chat };
}

const LISTS = { "/v1/projects": "postgres", "/v1/redis/databases": "redis", "/v1/streams": "stream", "/v1/storage/buckets": "bucket", "/v1/search/clusters": "search" };
const REF = { bucket: "name" };

function answerOrder(order, at, method, request, headers, body) {
  const path = request.pathname;
  const holds = holdsAt(order, at);
  // The app from the start, what it uses from the second step on.
  const cards = order.pieces.slice(0, at < CONNECT ? 1 : undefined);
  // A bucket goes by its name, and the fixtures' is called assets.
  const named = new Map(order.pieces.map((p) => [p.kind === "bucket" ? "assets" : p.ref, p.name]));
  const has = (ref) => cards.some((c) => c.ref === ref || c.name === named.get(ref));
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
  // Its secrets are left out: the canvas is only what the app is made of.
  if (path.startsWith("/v1/secrets")) return { status: 404, body: { error: "not_found" } };
  const theirs = new URL(request.href.replace(/(buckets\/)[^/?]+/, "$1assets"));
  const hit = answerAda(method, theirs, headers, body);
  if (!hit?.body || hit.status !== 200) return hit;
  const data = structuredClone(hit.body);
  if (path === "/v1/info") data.products.push("agents");
  // None of it cost anything before today.
  if (path === "/v1/workspace/spend") data.rows = [];
  if (path === "/v1/workspace/projects" || path === `/v1/workspace/projects/${SHOP}`) {
    const p = Array.isArray(data) ? data[0] : data;
    Object.assign(p, { name: order.project, description: "" });
    if (order.icon) p.icon = order.icon;
    p.resources = cards.map(({ kind, ref, at: [x, y] }) => ({ kind, ref, x, y, added_at: NOW - 90 }));
    if (Array.isArray(data) && order.project !== "shop") data.splice(1, 0, { ...structuredClone(hit.body[0]), id: "prj_lamps", resources: [], description: "" });
  }
  if (path === "/v1/apps" || path === "/v1/apps/services" || /^\/v1\/apps\/services\/[^/]+$/.test(path)) {
    const all = Array.isArray(data) ? data : data.services ?? [data];
    for (const s of all) {
      s.name = named.get(s.id) ?? s.name;
      s.source.repo = `acme/${order.project}`;
      const uses = order.pieces.find((p) => p.ref === s.id)?.uses ?? [];
      s.links = cards.filter((c) => uses.includes(c.ref)).map(({ kind, ref }) => ({ kind, ref }));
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
  const kind = LISTS[path];
  if (kind) {
    const [one] = data;
    const ref = one?.[REF[kind] ?? "id"];
    if (!one || !has(ref)) return ok([]);
    one.name = named.get(ref);
    if (kind === "redis") Object.assign(one, { host: `${one.name}.redis.roll.sh`, status: { ...one.status, state: at === ASLEEP ? "idle" : "active", used_memory: 1_400_000, keys: holds.keys } });
    if (kind === "postgres") {
      one.branches = one.branches.slice(0, 1);
      one.branches[0].storage_bytes = holds.stored;
      one.branches[0].endpoint.connections = holds.connections;
      if (at === ASLEEP) Object.assign(one.branches[0].endpoint, { state: "suspended", cu: 0, connections: 0 });
    }
    if (kind === "bucket") Object.assign(one, { url: `https://${one.name}.s3.roll.sh`, objects: holds.photos, bytes: 96_000_000, versions: holds.photos, version_bytes: 0, trash_bytes: 0 });
    if (kind === "search") {
      Object.assign(one, { host: `${one.name}.search.roll.sh`, url: `https://${one.name}.search.roll.sh`, indices: 1, docs: holds.documents, stored_bytes: 1_200_000, own_bytes: 1_200_000, status: at === ASLEEP ? { state: "asleep" } : { state: "loaded", in_flight: 0 } });
    }
  }
  return ok(data);
}

const prepare = ({ bot, view, project, chat }) => {
  // The page and the chat have the whole window, as with the desktop app's sidebar hidden.
  const style = document.createElement("style");
  style.textContent = `[data-shell-sidebar] { display: none !important } [data-shell-sidebar] + div { padding-left: 8px } html { --teammate-width: ${chat}px !important } [aria-label="Resize the teammate panel"], [aria-label="Teammate"] [role="separator"] { visibility: hidden }`;
  document.addEventListener("DOMContentLoaded", () => document.head.append(style));
  localStorage.setItem(`roll.canvas.${project}.view`, JSON.stringify(view));
  sessionStorage.setItem("roll.teammate", JSON.stringify({ open: true, view: { kind: "bot", owner: "acme", handle: bot } }));
};

export const orderShots = Object.entries(STORIES).flatMap(([key, story]) => {
  const order = { ...story, url: `https://${story.address}` };
  const name = story.bot[0].toUpperCase() + story.bot.slice(1);
  return ["dark", "light"].flatMap((scheme) => Array.from({ length: 6 }, (_, at) => ({
    name: `next/${scheme}-${key}-${at}`,
    scheme,
    path: `/dashboard/projects/${SHOP}`,
    viewport: { width: FRAME.width, height: FRAME.height },
    scale: 2,
    init: prepare,
    arg: { bot: story.bot, view: story.view, project: SHOP, chat: FRAME.chat },
    answer: answerOrder.bind(null, order, at),
    before: async (page) => {
      await page.getByRole("region", { name: `Conversation with ${name}` }).waitFor();
      // The message box is as tall as what it says once somebody has written in it, as they have.
      const box = page.getByRole("textbox", { name: `Message ${name}` });
      await box.fill("Make");
      await box.fill("");
      await box.blur();
      // Over nothing: the logo comes apart into dots when the pointer is near.
      await page.mouse.move(676, 690);
      await page.waitForTimeout(600);
    },
  })));
});
