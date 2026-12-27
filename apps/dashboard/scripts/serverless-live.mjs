// Goes through roll sqlite's and roll mysql's pages as a person does, against a real rolld: makes a
// database, writes and reads its rows, branches it, brings it back to an earlier moment, deletes it
// and undoes that. What the pages can't read, and every request that was refused, is said.
//
//   ROLL_PRODUCTS=sqlite,mysql,code ROLL_ADMIN_TOKEN=<token> rolld      (its API on 127.0.0.1:7070, a home of its own;
//                                                                       roll code says that the token is an admin's)
//   pnpm --filter dashboard build
//   ROLL_ADMIN_TOKEN=<token> NODE_PATH=<where playwright-core is> CHROME=<a Chromium> node apps/dashboard/scripts/serverless-live.mjs <directory> [sqlite|mysql]
//
// Its pictures go in <directory>. It takes over a minute: a database has to be a minute old to go back.

import { spawn } from "node:child_process";
import { mkdirSync } from "node:fs";
import { createRequire } from "node:module";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

const { chromium } = createRequire(import.meta.url)("playwright-core");
const [out = "/tmp/serverless-live", ...only] = process.argv.slice(2);
const PORT = Number(process.env.PORT ?? 3920);
const BASE = `http://127.0.0.1:${PORT}`;
const API = process.env.ROLL_API_URL ?? "http://127.0.0.1:7070";
const TOKEN = process.env.ROLL_ADMIN_TOKEN;
const name = `walk-${Date.now().toString(36)}`;

async function walk(browser, kind) {
  const said = [];
  const ctx = await browser.newContext({ viewport: { width: 1360, height: 850 }, colorScheme: "dark", locale: "en-US" });
  await ctx.addInitScript((token) => {
    localStorage.setItem("roll.code.token", token);
    localStorage.setItem("roll.operator", "1");
  }, TOKEN);
  const page = await ctx.newPage();
  page.on("pageerror", (e) => said.push(`PAGE ERROR ${e.message}`));
  page.on("response", async (r) => {
    const url = new URL(r.url());
    if (r.status() >= 400 && url.pathname.startsWith(`/v1/${kind}`)) said.push(`${r.status()} ${r.request().method()} ${url.pathname} ${(await r.text().catch(() => "")).slice(0, 300)}`);
  });
  const button = (label) => page.getByRole("button", { name: label, exact: true });
  const step = async (what, does) => {
    try {
      await does();
      console.log(`${kind}: ${what}`);
    } catch (e) {
      said.push(`${what}: ${String(e).split("\n").slice(0, 3).join(" ")}`);
    }
    await page.screenshot({ path: join(out, `${kind}-${what.replaceAll(" ", "-")}.png`), animations: "disabled" });
  };
  const place = async (at) => {
    const url = new URL(page.url());
    url.searchParams.set("place", at);
    await page.goto(url.href, { waitUntil: "load" });
  };
  const run = async (sql) => {
    const box = page.getByRole("textbox", { name: "SQL" });
    await box.fill(sql);
    const answered = page.waitForResponse((r) => r.url().includes("/query") && r.request().method() === "POST");
    await box.press("Control+Enter");
    const r = await answered;
    if (!r.ok()) throw new Error(`${sql}: ${await r.text()}`);
  };
  const rows = async (n) => {
    await run("select count(*) as n from orders");
    await page.getByText(String(n), { exact: true }).first().waitFor({ timeout: 5000 });
  };
  const start = Date.now();
  let id = "";
  await page.goto(`${BASE}/dashboard/${kind}`, { waitUntil: "load" });
  await step("made", async () => {
    await button("New database").click();
    await page.getByRole("textbox", { name: "Name", exact: true }).fill(name);
    await button("Create").click();
    await page.waitForURL(/open\/|card=/, { timeout: 15_000 });
    await page.getByText(name).first().waitFor();
    await page.waitForTimeout(1500);
    id = page.url().match(/(sq|my)-[a-z0-9]{12}/)[0];
  });
  await step("written", async () => {
    await place("sql");
    await run(kind === "sqlite" ? "create table orders (id integer primary key, email text not null)" : "create table orders (id bigint primary key auto_increment, email varchar(200) not null)");
    await run("insert into orders (email) values ('maya@example.com'), ('lee@example.com')");
    await rows(2);
  });
  await step("tables", async () => {
    await place("tables");
    await page.getByRole("option", { name: /orders/ }).click();
    await page.getByText("maya@example.com").first().waitFor({ timeout: 8000 });
  });
  const card = page.url();
  await step("branched", async () => {
    await place("past");
    await button("New branch").first().click();
    await page.getByRole("textbox", { name: "The branch's name" }).fill(`${name}-try`);
    await button("Make branch").click();
    await page.waitForURL(/branch=/, { timeout: 15_000 });
    await place("sql");
    // It asks first: a whole table's rows go.
    const box = page.getByRole("textbox", { name: "SQL" });
    await box.fill("delete from orders");
    await box.press("Control+Enter");
    // (The page has a button of the same name.)
    const yes = page.getByRole("alertdialog").or(page.getByRole("dialog")).getByRole("button", { name: `Run on ${name}-try` });
    await yes.waitFor({ timeout: 8000 });
    const answered = page.waitForResponse((r) => r.url().includes("/query") && r.request().method() === "POST");
    await yes.click();
    if (!(await answered).ok()) throw new Error("delete from orders was refused");
    await rows(0);
  });
  await step("untouched by its branch", async () => {
    await page.goto(card, { waitUntil: "load" });
    await place("sql");
    await rows(2);
    // A database goes back from when it's a minute old: to the second before this is written.
    await page.waitForTimeout(Math.max(0, start + 75_000 - Date.now()));
    await run("insert into orders (email) values ('late@example.com')");
    await rows(3);
  });
  await step("overview", async () => {
    await place("overview");
    await page.waitForTimeout(1500);
  });
  await step("brought back", async () => {
    await place("past");
    await page.waitForTimeout(1500);
    await button(`Restore ${name}`).first().click();
    const dialog = page.getByRole("alertdialog").or(page.getByRole("dialog")).last();
    await dialog.getByRole("textbox").fill(name);
    const answered = page.waitForResponse((r) => r.url().endsWith("/restore"));
    await dialog.getByRole("button", { name: `Restore ${name}` }).click();
    const r = await answered;
    if (!r.ok()) throw new Error(await r.text());
    await page.waitForTimeout(1500);
  });
  await step("settings", async () => {
    await place("settings");
    await page.waitForTimeout(1500);
  });
  await step("deleted", async () => {
    await button("Delete database").click();
    const typed = page.getByRole("textbox", { name: `Type ${name} to confirm` });
    await typed.fill(name);
    const answered = page.waitForResponse((r) => r.request().method() === "DELETE");
    await typed.press("Enter");
    const r = await answered;
    if (!r.ok()) throw new Error(await r.text());
  });
  await step("back again", async () => {
    await page.goto(`${BASE}/dashboard/${kind}`, { waitUntil: "load" });
    await button("Deleted").click();
    await page.locator("li", { hasText: id }).getByRole("button", { name: "Bring it back" }).click({ timeout: 8000 });
    await button("All").click();
    await page.locator("li", { hasText: id }).waitFor({ timeout: 8000 });
  });
  await ctx.close();
  for (const s of said) console.log(`${kind}: WRONG ${s}`);
  return said.length;
}

mkdirSync(out, { recursive: true });
const server = spawn(process.execPath, ["server.mjs", "-H", "127.0.0.1", "-p", String(PORT)], { cwd: fileURLToPath(new URL("..", import.meta.url)), stdio: "ignore", env: { ...process.env, ROLL_API_URL: API } });
let browser;
try {
  for (let i = 0; i < 50 && !(await fetch(BASE).catch(() => null)); i++) await new Promise((f) => setTimeout(f, 200));
  browser = await chromium.launch({ executablePath: process.env.CHROME });
  const wrong = await Promise.all((only.length ? only : ["sqlite", "mysql"]).map((kind) => walk(browser, kind)));
  process.exitCode = wrong.some(Boolean) ? 1 : 0;
} finally {
  await browser?.close();
  server.kill();
}
