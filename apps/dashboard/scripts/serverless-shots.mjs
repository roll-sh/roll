// Screenshots of roll sqlite's and roll mysql's pages, to look at them: the built dashboard, with every
// request to the API answered here (src/test/serverless-fake.ts, and marketing-shots/fixtures.mjs for the rest).
//
//   pnpm --filter dashboard build
//   NODE_PATH=<where playwright-core is> CHROME=<a Chromium> node apps/dashboard/scripts/serverless-shots.mjs <directory> [name…]
//
// It starts the dashboard on 127.0.0.1 by itself and stops it again. Each page is taken in dark, light and at phone width.

import { spawn } from "node:child_process";
import { mkdirSync } from "node:fs";
import { createRequire } from "node:module";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { answer as others } from "./marketing-shots/fixtures.mjs";
import { serverlessFake } from "../src/test/serverless-fake.ts";

const { chromium } = createRequire(import.meta.url)("playwright-core");
const [out = "/tmp/serverless-shots", ...only] = process.argv.slice(2);
const PORT = Number(process.env.PORT ?? 3919);
const BASE = `http://127.0.0.1:${PORT}`;
const API = "http://127.0.0.1:7070";
const DAY = 86_400_000;
const now = Date.now();

const rows = Array.from({ length: 60 }, (_, i) => [4821 - i, `${["maya", "lee", "iris", "tom", "jonas"][i % 5]}@example.com`, ["paid", "paid", "refunded", "new"][i % 4], 19.9 + ((i * 37) % 80), i % 7 ? null : "Leave it at the door", new Date(now - i * 5_400_000).toISOString().slice(0, 19).replace("T", " ")]);
const answer = (sql) => (/ordrs/.test(sql) ? { error: "no such table: ordrs", code: /`/.test(sql) ? "1146" : "SQLITE_ERROR" } : { columns: ["id", "email", "status", "total", "note", "created_at"], rows: /limit 1$/.test(sql) ? rows.slice(0, 1) : rows });

const column = (name, type, more = {}) => ({ name, type, not_null: true, nullable: false, default: null, primary_key: 0, generated: false, extra: "", key: "", comment: "", ...more });
const table = (kind, name, columns, foreign_keys = [], indexes = []) => ({ schema: "app", name, kind: "table", sql: "", comment: "", columns, foreign_keys, indexes: [...(kind === "mysql" ? [{ name: "PRIMARY", unique: true, type: "BTREE", columns: ["id"] }] : []), ...indexes] });
const schemaOf = (kind) => {
  const [int, text] = kind === "sqlite" ? ["INTEGER", "TEXT"] : ["bigint unsigned", "varchar(200)"];
  const id = column("id", int, { primary_key: 1, key: "PRI", extra: "auto_increment" });
  const link = { name: "orders_customer", columns: ["customer_id"], schema: "app", table: "customers", references: ["id"], on_update: "NO ACTION", on_delete: "CASCADE" };
  return {
    schemas: ["app"],
    tables: [
      table(kind, "customers", [id, column("email", text), column("name", text, { nullable: true, not_null: false })], [], [{ name: "customers_email", unique: true, partial: false, type: "BTREE", columns: ["email"], sql: "create unique index customers_email on customers (email)" }]),
      table(kind, "orders", [id, column("email", text), column("status", kind === "sqlite" ? text : "enum('new','paid','refunded')", { default: "new" }), column("total", kind === "sqlite" ? "REAL" : "decimal(10,2)"), column("note", text, { nullable: true, not_null: false }), column("created_at", kind === "sqlite" ? "DATETIME" : "timestamp", { default: "CURRENT_TIMESTAMP" })], [{ ...link, columns: ["email"], references: ["email"] }]),
      table(kind, "products", [id, column("name", text), column("price", kind === "sqlite" ? "REAL" : "decimal(10,2)")]),
      { ...table(kind, "sales_by_day", [column("day", "date"), column("total", int)]), kind: "view" },
    ],
  };
};
/** A project with one of each, a branch, and a new one nobody has used. */
function world() {
  const fake = serverlessFake({ answer });
  const of = (kind) => {
    const old = { created_ms: now - 64 * DAY, last_used_ms: now - 12 * 60_000, size_bytes: 48_300_000, schema: schemaOf(kind) };
    const shop = fake.add(kind, { name: "shop", ...old });
    fake.login(shop, kind === "sqlite" ? "app" : "app");
    fake.login(shop, "nightly report", "read_only");
    const branch = fake.add(kind, { name: "shop-try-search", parent_id: shop.id, ...old, created_ms: now - 2 * DAY, parent_at_ms: now - 2 * DAY });
    const fresh = fake.add(kind, { name: "notes" });
    fake.add(kind, { name: "shop-before-restore", ...old, deleted_ms: now - DAY, purge_ms: now + 6 * DAY });
    return { shop, branch, fresh };
  };
  const all = { sqlite: of("sqlite"), mysql: of("mysql") };
  const place = (kind, d, x, y) => ({ kind, ref: d.id, x, y, added_at: Math.floor(now / 1000), home: "here" });
  const project = { id: "prj_bakery", name: "bakery", description: "", icon: { kind: "monogram", color: "teal" }, created_at: Math.floor(now / 1000), role: "owner", resources: [place("sqlite", all.sqlite.shop, 100, 100), place("mysql", all.mysql.shop, 440, 100), place("sqlite", all.sqlite.fresh, 100, 320), place("mysql", all.mysql.fresh, 440, 320)] };
  const reply = (method, url, headers, body) => {
    if (url.pathname === "/v1/info") return { status: 200, body: { version: "0.42.0", node: "fra-1", products: ["postgres", "sqlite", "mysql"] } };
    if (url.pathname === "/v1/workspace/projects" && method === "GET") return { status: 200, body: [project] };
    if (url.pathname === "/v1/workspace/projects/prj_bakery") return { status: 200, body: project };
    return fake.ask(method, url.href, body) ?? others(method, url, headers, body);
  };
  return { all, reply };
}

const card = (kind, db, asked = "") => `/dashboard/projects/prj_bakery?card=${encodeURIComponent(`${kind}:${db.id}`)}${asked}`;
const show = (page, name) => page.getByRole("button", { name, exact: true }).first().click();
const type = async (page, sql) => {
  await page.getByRole("textbox", { name: "SQL" }).fill(sql);
  await page.getByRole("textbox", { name: "SQL" }).press("Control+Enter");
};
const each = (kind) => ({
  [`${kind}-overview`]: { path: (w) => card(kind, w[kind].shop) },
  [`${kind}-first`]: { path: (w) => card(kind, w[kind].fresh) },
  [`${kind}-connect`]: { path: (w) => card(kind, w[kind].shop), before: async (page) => (await show(page, "Connect"), await page.getByRole("dialog").getByRole("button", { name: ".env" }).click()) },
  [`${kind}-tables`]: { path: (w) => card(kind, w[kind].shop, "&place=tables") },
  [`${kind}-rows`]: { path: (w) => card(kind, w[kind].shop, "&place=tables"), before: (page) => page.getByRole("option", { name: /orders/ }).click() },
  [`${kind}-columns`]: { path: (w) => card(kind, w[kind].shop, "&place=tables&table=orders") },
  [`${kind}-sql`]: { path: (w) => card(kind, w[kind].shop, "&place=sql"), before: (page) => type(page, "select * from orders order by id desc limit 100;") },
  [`${kind}-sql-wrong`]: { path: (w) => card(kind, w[kind].shop, "&place=sql"), before: (page) => type(page, "select * from ordrs") },
  [`${kind}-past`]: { path: (w) => card(kind, w[kind].shop, "&place=past") },
  [`${kind}-settings`]: { path: (w) => card(kind, w[kind].shop, "&place=settings") },
  [`${kind}-list`]: { path: () => `/dashboard/${kind}` },
});
const SHOTS = { ...each("sqlite"), ...each("mysql"), canvas: { path: () => "/dashboard/projects/prj_bakery" } };
const LOOKS = { dark: { viewport: { width: 1360, height: 850 }, colorScheme: "dark" }, light: { viewport: { width: 1360, height: 850 }, colorScheme: "light" }, phone: { viewport: { width: 390, height: 844 }, colorScheme: "dark", hasTouch: true, isMobile: true } };

const cors = (req) => ({ "access-control-allow-origin": req.headers().origin ?? BASE, "access-control-allow-credentials": "true", "access-control-allow-headers": req.headers()["access-control-request-headers"] ?? "authorization, content-type", "access-control-allow-methods": "GET, POST, PUT, PATCH, DELETE", "access-control-expose-headers": "x-roll-next-after" });
async function shoot(browser, name, shot, look) {
  const { all, reply } = world();
  const said = new Set();
  const ctx = await browser.newContext({ deviceScaleFactor: 1, locale: "en-US", timezoneId: "Europe/Berlin", ...LOOKS[look] });
  await ctx.addInitScript((scheme) => {
    localStorage.setItem("roll.code.token", "roll_admin_demo");
    localStorage.setItem("roll.operator", "1");
    localStorage.setItem("theme", scheme);
  }, LOOKS[look].colorScheme);
  await ctx.route(`${API}/**`, (route) => {
    const req = route.request();
    if (req.method() === "OPTIONS") return route.fulfill({ status: 204, headers: cors(req) });
    let sent = null;
    try {
      sent = req.postDataJSON();
    } catch {}
    const url = new URL(req.url());
    const hit = reply(req.method(), url, req.headers(), sent);
    if (/^\/v1\/(sqlite|mysql)/.test(url.pathname) && (hit?.status ?? 404) >= 400) said.add(`${hit?.status ?? 404} ${req.method()} ${url.pathname}`);
    const { status, body, sse, headers = {} } = hit ?? { status: 404, body: { error: "not_found" } };
    return route.fulfill({ status, headers: { ...cors(req), ...headers }, contentType: sse === undefined ? "application/json" : "text/event-stream", body: sse ?? JSON.stringify(body) });
  });
  const page = await ctx.newPage();
  page.on("pageerror", (e) => said.add(`PAGE ERROR ${e.message}`));
  try {
    await page.goto(BASE + shot.path(all), { waitUntil: "load" });
    await page.waitForTimeout(1800);
    if (shot.before) {
      await shot.before(page);
      await page.waitForTimeout(700);
    }
  } catch (e) {
    said.add(String(e).split("\n")[0]);
  }
  const wide = await page.evaluate(() => document.documentElement.scrollWidth - innerWidth);
  if (wide > 0) said.add(`${wide}px wider than the window`);
  await page.screenshot({ path: join(out, `${name}-${look}.png`), animations: "disabled" });
  await ctx.close();
  console.log(`${name}-${look}${[...said].map((s) => `\n  ${s}`).join("")}`);
}

mkdirSync(out, { recursive: true });
const server = spawn(process.execPath, ["server.mjs", "-H", "127.0.0.1", "-p", String(PORT)], { cwd: fileURLToPath(new URL("..", import.meta.url)), stdio: "ignore" });
let browser;
try {
  for (let i = 0; i < 50 && !(await fetch(BASE).catch(() => null)); i++) await new Promise((f) => setTimeout(f, 200));
  browser = await chromium.launch({ executablePath: process.env.CHROME });
  const jobs = Object.entries(SHOTS).filter(([name]) => !only.length || only.some((o) => name.includes(o))).flatMap(([name, shot]) => Object.keys(LOOKS).map((look) => () => shoot(browser, name, shot, look)));
  await Promise.all(Array.from({ length: 4 }, async () => { for (let job = jobs.shift(); job; job = jobs.shift()) await job(); }));
} finally {
  await browser?.close();
  server.kill();
}
