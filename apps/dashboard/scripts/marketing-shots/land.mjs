// The home hero's hills as a still, for the moment before the canvas can draw them
// (DitherScape's `valley`, components/marketing/dither-scape.tsx). One pixel a cell, so it's a few
// KB: globals.css scales it up and cuts it into dots. Run it again after changing the valley:
//
//   pnpm --filter dashboard dev --port 3000 &
//   NODE_PATH=/tmp/roll-pw/node_modules DASH_URL=http://localhost:3000 node apps/dashboard/scripts/marketing-shots/land.mjs

import { writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";

const { chromium } = createRequire(process.env.NODE_PATH ? `${process.env.NODE_PATH}/` : import.meta.url)("playwright-core");
const OUT = fileURLToPath(new URL("../../src/assets/marketing/stage-land.webp", import.meta.url));

const browser = await chromium.launch();
const page = await browser.newPage({ viewport: { width: 3200, height: 1200 }, colorScheme: "dark", reducedMotion: "reduce" });
await page.goto(process.env.DASH_URL ?? "http://localhost:3000", { waitUntil: "load" });
await page.waitForSelector(".stage-sky canvas");
await page.waitForTimeout(1500);
const { url, size } = await page.evaluate(() => {
  const from = document.querySelector(".stage-sky canvas");
  const [w, h] = [from.width / 2, from.height / 2];
  const px = from.getContext("2d").getImageData(0, 0, from.width, from.height).data;
  const to = Object.assign(document.createElement("canvas"), { width: w, height: h });
  const image = new ImageData(w, h);
  for (let y = 0; y < h; y++) for (let x = 0; x < w; x++) image.data[(y * w + x) * 4 + 3] = px[(y * 2 * from.width + x * 2) * 4 + 3] > 0 ? 255 : 0;
  to.getContext("2d").putImageData(image, 0, 0);
  return { url: to.toDataURL("image/webp", 1), size: [w, h] };
});
await browser.close();
const bytes = Buffer.from(url.split(",")[1], "base64");
writeFileSync(OUT, bytes);
console.log(`${OUT} ${size.join("×")} ${(bytes.length / 1024).toFixed(1)} KB`);
