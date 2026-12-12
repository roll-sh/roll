// roll previews' photo shrinking (docs/previews.md, "Its pictures and fonts, from roll"): a
// replay's photo past 1 MiB decoded and drawn smaller by Chromium in roll's browsers image
// (`runtime::BROWSERS_IMAGE`), with no network, so rolld never decodes a page's picture itself.
// On stdin a JSON line a photo: {d (base64), type, scale (0 to 1), side, max}. On stdout a JSON
// line a photo, in order: {webp (base64)}, or {why}. The photos are the page's: roll reads back
// only a WebP within its caps, and only the reasons it knows.
const pw = require("playwright-core");
const readline = require("readline");

(async () => {
  const asked = [];
  for await (const line of readline.createInterface({ input: process.stdin, crlfDelay: Infinity })) if (line.trim()) asked.push(line);
  const browser = await pw.chromium.launch();
  const page = await browser.newPage();
  for (const line of asked) {
    let out;
    try {
      out = await page.evaluate(async ({ d, type, scale, side, max }) => {
        const bytes = Uint8Array.from(atob(d), (c) => c.charCodeAt(0));
        let bmp;
        try {
          // Its own orientation first (a phone's photo's EXIF), as a browser shows it.
          bmp = await createImageBitmap(new Blob([bytes], { type }));
        } catch {
          return { why: "it doesn't decode" };
        }
        const w = Math.max(1, Math.min(side, Math.round(bmp.width * scale)));
        const h = Math.max(1, Math.min(side, Math.round(bmp.height * scale)));
        const canvas = new OffscreenCanvas(w, h);
        const g = canvas.getContext("2d");
        g.imageSmoothingQuality = "high";
        g.drawImage(bmp, 0, 0, w, h);
        bmp.close();
        for (const quality of [0.85, 0.75, 0.6]) {
          const blob = await canvas.convertToBlob({ type: "image/webp", quality });
          if (blob.size > max) continue;
          const buf = new Uint8Array(await blob.arrayBuffer());
          let s = "";
          for (let i = 0; i < buf.length; i += 0x8000) s += String.fromCharCode(...buf.subarray(i, i + 0x8000));
          return { webp: btoa(s) };
        }
        return { why: "still past 1 MiB" };
      }, JSON.parse(line));
    } catch {
      out = { why: "it couldn't be drawn" };
    }
    process.stdout.write(JSON.stringify(out) + "\n");
  }
  await browser.close();
})().catch(() => process.exit(1));
