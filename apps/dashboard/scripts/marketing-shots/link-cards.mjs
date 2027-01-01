// The pictures a link to a marketing page is shown with in a chat or a post (`og:image`, lib/site-pages.ts):
// the home page's crew at work, the All products page's shelves, the pricing page's scale, three things off the free tools' bench, and every product's own drawing from
// its card on the home page with what the card says. The documentation's is a command of its own, and the comparison
// pages' the companies on their line. Run it again after changing one of those, and look at each at 400 px wide, which is
// how Discord shows it:
//
//   NODE_PATH=/tmp/roll-pw/node_modules DASH_URL=http://localhost:3000 node apps/dashboard/scripts/marketing-shots/link-cards.mjs [home products docs compare tools redis …]
//
// Chats keep a picture by its address: to replace one that was shared already, give it another name there.

import { mkdirSync, statSync } from "node:fs";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";

const { chromium } = createRequire(process.env.NODE_PATH ? `${process.env.NODE_PATH}/` : import.meta.url)("playwright-core");
const BASE = process.env.DASH_URL ?? "http://localhost:3000";
const OUT = fileURLToPath(new URL("../../public/opengraph-image/", import.meta.url));
const SIZE = { width: 1200, height: 630 };

/** Each product's drawing: how large it is (`--u`, cards.css), its words' size, and where they break. */
const PRODUCTS = {
  apps: { name: "Apps", words: "Puts your\nwebsite online." },
  postgres: { name: "Postgres", u: 1.42, size: 76, words: "The database\nbehind your app." },
  agents: { name: "Agents", words: "Bots that write\nyour code." },
  code: { name: "Code", u: 1.5, words: "The home of\nyour code." },
  redis: { name: "Redis", size: 80, words: "Remembers\nthings, very fast." },
  storage: { name: "Storage", words: "Keeps your\nphotos and files." },
  previews: { name: "Previews", words: "Shows a change\nbefore it’s live." },
  search: { name: "Search", u: 1.55, words: "Finds it,\ntypos and all." },
  gateway: { name: "Gateway", u: 1.45, words: "One AI plan is empty?\nOn to the next." },
  tasks: { name: "Tasks", words: "Does the job\nevery morning." },
  secrets: { name: "Secrets", words: "Keeps passwords\nand keys safe." },
  queues: { name: "Queues", words: "Lines up\nthe work." },
  streams: { name: "Streams", words: "Tells everyone\nwhat happened." },
  nosql: { name: "NoSQL", words: "Holds millions\nof rows." },
  access: { name: "Access & MCP", words: "You say what\nagents may do." },
};

const CSS = `
  body > :not(.og):not(:has(.hc-wrap)):not(:has(.al-stage)):not(:has(.ps-scale)) { visibility: hidden }
  header { display: none !important }
  .og { position: fixed; inset: 0; z-index: 100000; overflow: hidden; color: #ededed; pointer-events: none }
  .og-logo { position: absolute; left: 56px; top: 44px; display: flex; align-items: center; gap: 14px; font-size: 40px; font-weight: 600; line-height: 1.5; letter-spacing: -0.05em }
  .og-logo svg { width: 44px; height: 44px }
  .og-logo i { margin-left: -2px; color: #a1a1a1; font-style: normal; font-weight: 500 }
  .og p { position: absolute; left: 52px; top: 116px; margin: 0; font-weight: 600; letter-spacing: -0.05em; line-height: 0.98; white-space: pre }`;

/** The logo, and the words under it, over whatever is drawn. */
const words = (page, { name, text, size, ground }) =>
  page.evaluate(({ name, text, size, ground }) => {
    document.querySelector(".og")?.remove();
    const over = document.body.appendChild(Object.assign(document.createElement("div"), { className: "og" }));
    if (ground) over.style.background = ground;
    const logo = over.appendChild(Object.assign(document.createElement("div"), { className: "og-logo" }));
    const mark = window.ogMark.cloneNode(true);
    logo.append(mark, "roll");
    if (name) logo.appendChild(Object.assign(document.createElement("i"), { textContent: name }));
    const p = over.appendChild(Object.assign(document.createElement("p"), { textContent: text }));
    p.style.fontSize = `${size}px`;
  }, { name, text, size, ground });

const browser = await chromium.launch(process.env.CHROME ? { executablePath: process.env.CHROME } : {});
const open = async (path) => {
  const context = await browser.newContext({ viewport: SIZE, colorScheme: "dark", reducedMotion: "reduce", bypassCSP: true });
  const page = await context.newPage();
  await page.goto(`${BASE}${path}`, { waitUntil: "load" });
  await page.addStyleTag({ content: CSS });
  // Horizon as `public/brand` has it (packages/brand), in the page's own foreground.
  await page.evaluate(async () => {
    const svg = new DOMParser().parseFromString(await (await fetch("/brand/horizon-light.svg")).text(), "image/svg+xml").documentElement;
    svg.setAttribute("fill", "#ededed");
    window.ogMark = document.importNode(svg, true);
  });
  await page.waitForTimeout(2000);
  return page;
};
mkdirSync(OUT, { recursive: true });
const save = async (page, name) => {
  const path = `${OUT}${name}.png`;
  await page.screenshot({ path });
  // A phone's chat app skips a picture over about 300 KB.
  console.log(`${name}.png ${(statSync(path).size / 1024).toFixed(0)} KB`);
};

const asked = process.argv.slice(2);
const wanted = (name) => !asked.length || asked.includes(name);

if (wanted("home")) {
  const page = await open("/");
  await words(page, { text: "The cloud your\nagents ship to.", size: 134, ground: "#000" });
  await page.evaluate(() => {
    document.querySelector(".og p").style.cssText += "left:50px;top:112px;line-height:.94";
    document.querySelectorAll(".hn-seat > div:first-child").forEach((seat, i) => {
      const bot = document.querySelector(".og").appendChild(seat.cloneNode(true));
      bot.style.cssText = `position:absolute;margin:0;width:264px;bottom:-1px;left:${[56, 468, 880][i]}px`;
    });
  });
  await save(page, "home");
}
if (wanted("products")) {
  const page = await open("/products");
  // What it says is on the picture already, and nothing on a shelf has to be explained there.
  await page.addStyleTag({ content: `.al-words { visibility: hidden !important } .al-ball, .al-for, .al-dot, .al-many, .al-few, .al-name small { display: none !important }
    .al-stage { position: fixed !important; z-index: 99999; top: 0; left: 0; width: 1440px !important; transform-origin: 0 0; background: #000 }` });
  await words(page, { text: "The full\nserverless stack.", size: 62 });
  await page.evaluate(() => {
    const stage = document.querySelector(".al-stage");
    const scale = 1200 / 1440;
    stage.style.transform = `translateY(${630 + 25 - stage.offsetHeight * scale}px) scale(${scale})`;
  });
  await save(page, "products");
}
if (wanted("docs")) {
  const page = await open("/docs");
  await words(page, { name: "Docs", text: "How to do it,\nstep by step.", size: 104, ground: "#000" });
  await page.evaluate(() => {
    const sheet = document.querySelector(".og").appendChild(document.createElement("div"));
    sheet.style.cssText = "position:absolute;left:56px;right:-40px;top:372px;bottom:-40px;padding:38px 44px;border:1px solid #2a2a2a;border-radius:20px;background:#0a0a0a;font:500 38px/1.75 var(--font-mono),monospace;letter-spacing:-.03em;white-space:pre";
    const line = (text, color, mark = "") => {
      const p = sheet.appendChild(Object.assign(document.createElement("div"), { textContent: mark + text }));
      p.style.color = color;
    };
    line("roll up", "#ededed", "$ ");
    line("https://lampshop.up.roll.site", "#4c8dff");
    line("roll logs -f", "#ededed", "$ ");
  });
  await save(page, "docs");
}
if (wanted("tools")) {
  const page = await open("/tools");
  await words(page, { text: "Ten small\ntools, free.", size: 104, ground: "#0c0c0c radial-gradient(circle, #ededed33 1.2px, #0000 1.7px) 50% 0 / 22px 22px" });
  await page.evaluate(() => {
    const over = document.querySelector(".og");
    for (const [slug, at] of [["cron", "left:556px;top:56px;width:272px"], ["github-actions-cost", "left:1010px;top:50px;width:350px;rotate:2.5deg;zoom:.85"], ["ai-crawlers", "left:56px;top:412px;width:1088px"]]) {
      // The list around it has its colour and its paper.
      const thing = document.querySelector(`[data-tool="${slug}"]`).cloneNode(true);
      thing.querySelectorAll("h2, h2 + p").forEach((e) => e.remove());
      thing.style.cssText += `;position:absolute;margin:0;${at}`;
      const bench = over.appendChild(Object.assign(document.createElement("div"), { className: "tl-bench" }));
      bench.style.cssText = "position:static;background:none;box-shadow:none;overflow:visible";
      bench.append(thing);
    }
  });
  await page.addStyleTag({ content: ".og .tl-bench::before, .og .tl-bench::after { display: none } .og .tl-thing-art { rotate: none !important; transform: none !important } .og .tl-bench p { position: static; letter-spacing: normal; line-height: inherit; white-space: normal }" });
  await save(page, "tools");
}
if (wanted("pricing")) {
  const page = await open("/pricing");
  await page.evaluate(() => document.querySelector("#month").scrollIntoView());
  await page.waitForTimeout(3000);
  await words(page, { text: "What roll\ncosts.", size: 118, ground: "#000" });
  await page.evaluate(() => {
    const scale = document.querySelector(".ps-scale");
    scale.style.cssText += "position:absolute;right:56px;top:-64px;width:480px;max-width:none;margin:0";
    const over = document.querySelector(".og");
    over.classList.add("ps-page");
    over.appendChild(scale);
  });
  await page.waitForTimeout(500);
  await save(page, "pricing");
}
if (wanted("compare")) {
  const page = await open("/compare");
  await words(page, { text: "What do you\nuse today?", size: 104, ground: "#000" });
  // Seven of them on the line, one from each need or two, and roll under it.
  await page.evaluate(() => {
    const og = document.querySelector(".og");
    og.querySelector("p").style.top = "122px";
    const row = og.appendChild(document.createElement("div"));
    row.style.cssText = "position:absolute;left:0;right:0;top:0;height:498px;padding:0 64px 26px;display:flex;align-items:flex-end;justify-content:space-between;border-bottom:2px solid #ededed";
    for (const slug of ["heroku", "vercel", "railway", "e2b", "upstash", "algolia", "doppler"]) {
      const mark = document.querySelector(`.cp-shelf a[href$="roll-vs-${slug}"] svg`).cloneNode(true);
      mark.style.cssText += "width:88px;height:88px";
      row.append(mark);
    }
    const mark = og.appendChild(window.ogMark.cloneNode(true));
    mark.style.cssText = "position:absolute;left:50%;top:520px;width:84px;height:84px;translate:-50% 0";
  });
  await save(page, "compare");
}
const slugs = Object.keys(PRODUCTS).filter(wanted);
if (slugs.length) {
  const page = await open("/");
  await page.evaluate(() => document.querySelector("#products").scrollIntoView());
  await page.waitForTimeout(3000);
  for (const slug of slugs) {
    const { name, u = 1.8, size = 82, words: text } = PRODUCTS[slug];
    const tag = await page.addStyleTag({ content: `
      .hc-light { display: none } .hc-wrap { width: 1200px !important; position: fixed !important; inset: 0 auto auto 0; z-index: 99999 }
      .hc-grid { display: block !important } .hc-grid > li { display: none !important }
      .hc-grid > li[data-slug="${slug}"][data-slug] { --u: ${u}px !important; display: block !important; width: 1200px !important }
      .hc-grid > li .hc-card { height: 630px !important; border: 0 !important; border-radius: 0 !important }
      .hc-card > :is(h3, p) { visibility: hidden } .hc-sheet { left: auto !important; right: 0 !important; translate: none !important }` });
    await words(page, { name, text, size });
    await page.waitForTimeout(700);
    await save(page, slug);
    await tag.evaluate((e) => e.remove());
  }
}
await browser.close();
