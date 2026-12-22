// The home page's preview section (components/marketing/preview-chat.tsx): a shop's product page with
// each set of the section's three asks done, and the toolbar a preview has on it, on its own. The
// shop is a static page that takes `?photo=home&color=fern&bundle=1`; the toolbar is roll's own,
// `crates/roll-previews/src/feedback.js`, filled in as the preview's proxy does.
//
//   NODE_PATH=/tmp/roll-pw/node_modules SHOP_DIR=/tmp/roll-demo-shop node apps/dashboard/scripts/marketing-shots/previews.mjs
//
// Needs what shots.mjs needs. Full Chrome tiles some of these pictures, so point CHROME at a
// chrome-headless-shell. WebPs go to src/assets/marketing/shop/<wide|phone>-<asks done>.webp
// and toolbar.webp.

import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, statSync } from "node:fs";
import { createRequire } from "node:module";
import { extname, join } from "node:path";
import { fileURLToPath } from "node:url";

const { chromium } = createRequire(process.env.NODE_PATH ? `${process.env.NODE_PATH}/` : import.meta.url)("playwright-core");
const CHROME = process.env.CHROME ?? "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
const SHOP_DIR = process.env.SHOP_DIR ?? "/tmp/roll-demo-shop";
const PNG_DIR = "/tmp/roll-dash-shots/shop";
const WEBP_DIR = fileURLToPath(new URL("../../src/assets/marketing/shop", import.meta.url));
const HOST = "https://web-pr1271-shop.preview.roll.site";
const FLAGS = ["photo=home", "color=fern", "bundle=1"];
const SIZES = { wide: { width: 960, height: 680 }, phone: { width: 390, height: 560 } };
const TYPES = { ".html": "text/html", ".css": "text/css", ".js": "text/javascript", ".webp": "image/webp", ".png": "image/png", ".jpg": "image/jpeg", ".svg": "image/svg+xml", ".woff2": "font/woff2" };

/** The toolbar as `feedback_script` (roll-previews' runtime.rs) fills it in for a member of the team. */
const toolbar = Object.entries({
  __ROLL_RECORDER__: "null", __ROLL_CANVAS__: "false", __ROLL_TARGET__: '"https://roll.sh/dashboard/projects/prj_shop/previews?preview=pv_lamp"', __ROLL_GUEST__: "false",
  __ROLL_SCREEN__: "false", __ROLL_OWN__: "false", __ROLL_SESSIONS__: "0", __ROLL_DRAFT__: "false", __ROLL_MAIN__: "true", __ROLL_FLAGS_COOKIE__: '"roll_flags"', __ROLL_FLAGS__: "[]",
}).reduce((js, [name, value]) => js.replaceAll(name, value), readFileSync(fileURLToPath(new URL("../../../../crates/roll-previews/src/feedback.js", import.meta.url)), "utf8"));

/** The corner of the wide page the toolbar sits in, shadow and all. */
const CORNER = { width: 192, height: 72 };

function serve(route) {
  const { pathname } = new URL(route.request().url());
  if (pathname === "/__roll/feedback.js") return route.fulfill({ contentType: "text/javascript; charset=utf-8", body: toolbar });
  if (pathname === "/__roll/feedback.json") return route.fulfill({ json: [] });
  if (pathname === "/__roll/review.json") return route.fulfill({ json: { compared: false, pages: [] } });
  if (pathname === "/__toolbar") return route.fulfill({ contentType: "text/html", body: '<!doctype html><body><script src="/__roll/feedback.js"></script></body>' });
  const file = join(SHOP_DIR, pathname === "/" ? "index.html" : pathname);
  if (!existsSync(file)) return route.fulfill({ status: 404, body: "" });
  return route.fulfill({ contentType: TYPES[extname(file)] ?? "application/octet-stream", body: readFileSync(file) });
}

async function shoot(page, name, options) {
  const png = join(PNG_DIR, `${name}.png`);
  const webp = join(WEBP_DIR, `${name}.webp`);
  await page.screenshot({ path: png, animations: "disabled", ...options });
  execFileSync("cwebp", ["-quiet", "-q", "84", "-sharp_yuv", png, "-o", webp]);
  console.log(`${name}: ${Math.round(statSync(webp).size / 1024)} KB`);
}

mkdirSync(PNG_DIR, { recursive: true });
mkdirSync(WEBP_DIR, { recursive: true });
const browser = await chromium.launch({ executablePath: CHROME });
try {
  for (const [size, viewport] of Object.entries(SIZES)) {
    const page = await browser.newPage({ viewport, deviceScaleFactor: 2 });
    page.on("pageerror", (e) => console.log(`  page error: ${e.message}`));
    await page.route(`${HOST}/**`, serve);
    for (let set = 0; set < 1 << FLAGS.length; set++) {
      const done = FLAGS.map((_, i) => (set >> i) & 1);
      const name = `${size}-${done.join("")}`;
      await page.goto(`${HOST}/?${FLAGS.filter((_, i) => done[i]).join("&")}`, { waitUntil: "networkidle" });
      await page.waitForTimeout(400);
      await shoot(page, name);
    }
    // Where each ask shows, in percent of the picture (`ASKS` in preview-chat.tsx).
    for (const selector of [".stage", "fieldset", "#bundle"]) {
      const box = await page.locator(selector).first().boundingBox();
      console.log(`  ${size} ${selector}: ${box && [box.x / viewport.width, box.y / viewport.height, box.width / viewport.width, box.height / viewport.height].map((n) => Math.round(n * 1000) / 10).join(", ")}`);
    }
    if (size === "wide") {
      await page.goto(`${HOST}/__toolbar`, { waitUntil: "networkidle" });
      await page.waitForTimeout(400);
      await shoot(page, "toolbar", { omitBackground: true, clip: { x: viewport.width - CORNER.width, y: viewport.height - CORNER.height, ...CORNER } });
    }
    await page.close();
  }
} finally {
  await browser.close();
}
