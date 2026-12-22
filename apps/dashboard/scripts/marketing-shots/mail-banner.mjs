// The banner of roll's mails (roll-accounts' `mail::page`): mail-banner.tsx as a PNG, since mail
// programs draw neither SVG nor a canvas. Run it again after changing that file:
//
//   pnpm --filter dashboard dev --port 3000 &
//   NODE_PATH=/tmp/roll-pw/node_modules DASH_URL=http://localhost:3000 node apps/dashboard/scripts/marketing-shots/mail-banner.mjs

import { statSync } from "node:fs";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";

const { chromium } = createRequire(process.env.NODE_PATH ? `${process.env.NODE_PATH}/` : import.meta.url)("playwright-core");
const OUT = fileURLToPath(new URL("../../public/brand/mail-crew.png", import.meta.url));

const browser = await chromium.launch({ executablePath: process.env.CHROMIUM });
// As wide as the mail. The dev server compiles the picture and gives it the site's styles.
const page = await browser.newPage({ viewport: { width: 560, height: 820 }, deviceScaleFactor: 2, colorScheme: "dark", reducedMotion: "reduce" });
await page.goto(`${process.env.DASH_URL ?? "http://localhost:3000"}/signin`, { waitUntil: "load" });
await page.evaluate(() => import("/scripts/marketing-shots/mail-banner.tsx").then((m) => m.mount()));
await page.waitForSelector("#mail-banner canvas");
await page.waitForTimeout(2500);
const box = await page.locator("#mail-banner").boundingBox();
await page.screenshot({ path: OUT, clip: { ...box, height: Math.floor(box.height) } });
await browser.close();
console.log(`${OUT} ${box.width}×${Math.floor(box.height)} ${(statSync(OUT).size / 1024).toFixed(1)} KB`);
