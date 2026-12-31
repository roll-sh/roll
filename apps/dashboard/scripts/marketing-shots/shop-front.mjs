// The photos on the lamp shop's front page (components/marketing/home-next/sites.tsx), cut out of the
// lamp page's pictures (previews.mjs) with the "Bestseller" label painted over with the wall around it.
//
//   NODE_PATH=/tmp/roll-pw/node_modules CHROME=… node apps/dashboard/scripts/marketing-shots/shop-front.mjs

import { execFileSync } from "node:child_process";
import { readFileSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";

const { chromium } = createRequire(process.env.NODE_PATH ? `${process.env.NODE_PATH}/` : import.meta.url)("playwright-core");
const browser = await chromium.launch({ executablePath: process.env.CHROME ?? "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" });
/** Without the photo's round corners. */
const ROUND = ["-crop", "24", "0", "616", "820"];
const asset = (path) => fileURLToPath(new URL(`../../src/assets/marketing/${path}.webp`, import.meta.url));
try {
  const page = await browser.newPage();
  for (const [name, from] of [["blue", "shop/wide-100"], ["green", "shop/wide-110"]]) {
    const png = await page.evaluate(async (src) => {
      const img = new Image();
      img.src = src;
      await img.decode();
      const canvas = Object.assign(document.createElement("canvas"), { width: 640, height: 820 });
      const c = canvas.getContext("2d");
      c.drawImage(img, 68, 282, 640, 820, 0, 0, 640, 820);
      // The wall is lit from the right, so each side of the label fades into the other.
      const wall = c.getImageData(0, 0, 640, 820).data;
      const at = (x, y) => [0, 1, 2].map((k) => { let sum = 0; for (let d = -4; d < 4; d++) sum += wall[((y + d) * 640 + x) * 4 + k]; return sum / 8; });
      const [l, r, t, b] = [16, 204, 16, 96];
      for (let y = t; y < b; y++) {
        const [left, right] = [at(l - 4, y), at(r + 4, y)];
        for (let x = l; x < r; x++) {
          const f = (x - l) / (r - l);
          const grain = Math.random() * 3 - 1.5;
          c.fillStyle = `rgb(${left.map((v, k) => v * (1 - f) + right[k] * f + grain).join(",")})`;
          c.fillRect(x, y, 1, 1);
        }
      }
      return canvas.toDataURL("image/png").split(",")[1];
    }, `data:image/webp;base64,${readFileSync(asset(from)).toString("base64")}`);
    writeFileSync(`/tmp/front-${name}.png`, Buffer.from(png, "base64"));
    execFileSync("cwebp", ["-quiet", "-q", "86", "-sharp_yuv", ...ROUND, `/tmp/front-${name}.png`, "-o", asset(`next/front-${name}`)]);
  }
} finally {
  await browser.close();
}
