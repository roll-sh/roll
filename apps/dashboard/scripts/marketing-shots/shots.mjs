// Screenshots of the real dashboard for the marketing pages, against the made-up rolld in
// fixtures.mjs (every request to the API is answered by Playwright; nothing else is changed).
//
//   pnpm --filter dashboard build
//   (cd apps/dashboard && node server.mjs -H 127.0.0.1 -p 3918) &
//   NODE_PATH=/tmp/roll-pw/node_modules node apps/dashboard/scripts/marketing-shots/shots.mjs [name…]
//
// It needs playwright-core (`npm i --prefix /tmp/roll-pw playwright-core`, or run it with
// `npx -p playwright-core node …`) and Google Chrome. PNGs go to /tmp/roll-dash-shots, WebPs to
// src/assets/marketing/dash-<name>.webp (cwebp). `deploy [dark-3…]` renders the home page's hero.
// `probe <path>` renders one page and lists what it asked for that the fixtures don't answer.

import { execFileSync } from "node:child_process";
import { mkdirSync, statSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { NOW, standInAcme } from "./account.mjs";
import { SHOP, answerAda, setScene } from "./fixtures.mjs";

const { chromium } = createRequire(import.meta.url)("playwright-core");

const BASE = process.env.DASH_URL ?? "http://127.0.0.1:3918";
const API = "http://127.0.0.1:7070";
const CHROME = process.env.CHROME ?? "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
const PNG_DIR = "/tmp/roll-dash-shots";
// 1360×850 at 3×: the marketing tour zooms in to twice the page's own size, and stays sharp on a 2× screen.
const SCALE = 3;
const WEBP_DIR = join(dirname(fileURLToPath(import.meta.url)), "../../src/assets/marketing");

/** Each shot: the page, the scheme, and what to do before the picture. */
const SHOTS = {
  streams: { path: "/dashboard/open/stream/st_orders", locale: "en-GB" },
  service: { path: "/dashboard/open/service/svc_web" },
  secrets: { path: `/dashboard/projects/${SHOP}?card=secrets&item=%2FDATABASE_URL` },
  // What people typed stays hidden until somebody asks for it.
  search: {
    path: "/dashboard/open/search/sc_catalog",
    scene: { loaded: true },
    before: async (page) => {
      await page.getByRole("button", { name: "Show the words" }).click();
      await page.waitForTimeout(500);
    },
  },
  // The repo's pages load on the server when opened directly, out of the fixtures' reach: open
  // the code page and follow the link, so they load in the browser.
  code: {
    path: "/dashboard/code",
    before: async (page) => {
      await page.getByTitle("acme/shop").click();
      await page.waitForURL("**/acme/shop");
      await page.getByRole("link", { name: /^Queue/ }).click();
      await page.waitForTimeout(2500);
    },
  },
  postgres: { path: "/dashboard/open/postgres/proj_main" },
};

async function open(browser, shot, unmatched) {
  const { path, scheme = "dark" } = shot;
  setScene(shot.scene);
  const ctx = await browser.newContext({ viewport: shot.viewport ?? { width: 1360, height: 850 }, deviceScaleFactor: shot.scale ?? SCALE, colorScheme: scheme, reducedMotion: "reduce", locale: shot.locale ?? "en-US", timezoneId: "Europe/Berlin" });
  // The day stands still, so no clock or count is caught between two digits.
  await ctx.clock.setFixedTime(NOW * 1000);
  await ctx.addInitScript(standInAcme);
  if (shot.init) await ctx.addInitScript(shot.init);
  await ctx.route(`${API}/**`, (route) => {
    const req = route.request();
    const url = new URL(req.url());
    const headers = cors(req);
    if (req.method() === "OPTIONS") return route.fulfill({ status: 204, headers });
    let sent = null;
    try {
      sent = req.postDataJSON();
    } catch {}
    const hit = (shot.answer ?? answerAda)(req.method(), url, req.headers(), sent);
    if (!hit) unmatched.add(`${req.method()} ${url.pathname}${url.search}`);
    const { status, body, sse } = hit ?? { status: 404, body: { error: "not_found" } };
    if (sse !== undefined) return route.fulfill({ status, headers, contentType: "text/event-stream", body: sse });
    return route.fulfill({ status, headers, contentType: "application/json", body: JSON.stringify(body) });
  });
  const page = await ctx.newPage();
  page.on("pageerror", (e) => unmatched.add(`PAGE ERROR ${e.message}`));
  page.on("console", (m) => m.type() === "error" && !m.text().includes("404") && unmatched.add(`CONSOLE ${m.text().slice(0, 400)}`));
  await page.goto(BASE + path);
  // A page that asks again and again (a followed log) never goes quiet.
  await page.waitForLoadState("networkidle", { timeout: 12_000 }).catch(() => {});
  await page.waitForTimeout(shot.wait ?? 1500);
  return { ctx, page };
}

/** The dashboard sends credentials and an Authorization header, so a wildcard won't do. */
const cors = (req) => ({
  "access-control-allow-origin": req.headers().origin ?? BASE,
  "access-control-allow-credentials": "true",
  "access-control-allow-headers": req.headers()["access-control-request-headers"] ?? "authorization, content-type",
  "access-control-allow-methods": "GET, POST, PUT, PATCH, DELETE",
});

async function shoot(browser, name, shot) {
  const unmatched = new Set();
  const { ctx, page } = await open(browser, shot, unmatched);
  const png = join(PNG_DIR, `${name}.png`);
  try {
    await shot.before?.(page);
  } catch (e) {
    // What it looked like where it stopped.
    await page.screenshot({ path: png });
    throw new Error(`${name} stopped at ${page.url()} (${png}): ${e.message.split("\n")[0]}; ${[...unmatched].join("; ")}`);
  }
  await page.screenshot({ path: png, animations: "disabled" });
  await ctx.close();
  const webp = join(WEBP_DIR, shot.name ? `${name}.webp` : `dash-${name}.webp`);
  mkdirSync(dirname(webp), { recursive: true });
  execFileSync("cwebp", ["-quiet", "-q", ...(shot.name ? ["87", "-sharp_yuv"] : ["82"]), png, "-o", webp]);
  console.log(`${name}: ${png}, ${webp} (${Math.round(statSync(webp).size / 1024)} KB)`);
  for (const u of unmatched) console.log(`  unmatched: ${u}`);
}

mkdirSync(PNG_DIR, { recursive: true });
mkdirSync(WEBP_DIR, { recursive: true });
const browser = await chromium.launch({ executablePath: CHROME });
try {
  const [first, ...rest] = process.argv.slice(2);
  if (first === "probe") {
    const unmatched = new Set();
    const { ctx, page } = await open(browser, { path: rest[0] ?? "/dashboard", scheme: rest[1], scale: 1 }, unmatched);
    await page.screenshot({ path: join(PNG_DIR, "probe.png") });
    await ctx.close();
    for (const u of unmatched) console.log(u);
  } else if (first === "deploy") {
    const { deploymentShots } = await import("./deploy.mjs");
    for (const shot of deploymentShots.filter((s) => !rest.length || rest.some((r) => s.name.includes(r)))) await shoot(browser, shot.name, shot);
  } else {
    const names = first ? [first, ...rest] : Object.keys(SHOTS);
    for (const name of names) await shoot(browser, name, SHOTS[name]);
  }
} finally {
  await browser.close();
}
