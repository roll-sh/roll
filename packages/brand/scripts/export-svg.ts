// Writes static SVG assets for the mark, and the PNGs mail needs. Run: pnpm --filter @roll/brand export
import { Resvg } from "@resvg/resvg-js";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { avatarSvg, horizonSvg, markSvg } from "../src/geometry.ts";

const out = new URL("../assets/", import.meta.url);
const icon = new URL("../../../apps/dashboard/public/icon.svg", import.meta.url);
const accent = "#4c8dff";

const files: Record<string, string> = {
  "mark-light.svg": markSvg({ color: "#fafafa" }),
  "mark-dark.svg": markSvg({ color: "#0a0a0a" }),
  "mark-accent-light.svg": markSvg({ color: "#fafafa", accent: accent }),
  "mark-accent-dark.svg": markSvg({ color: "#0a0a0a", accent: accent }),
  "mark-fine-light.svg": markSvg({ color: "#fafafa", step: 0.14, accent: accent }),
  "horizon-light.svg": horizonSvg({ color: "#fafafa" }),
  "horizon-dark.svg": horizonSvg({ color: "#0a0a0a" }),
  "avatar-dark.svg": avatarSvg(),
  "avatar-light.svg": avatarSvg({ background: "#fafafa", color: "#0a0a0a" }),
  "avatar-blue.svg": avatarSvg({ background: "#2f6fe8", color: "#fafafa" }),
};
const publicDir = new URL("../../../apps/dashboard/public/brand/", import.meta.url);
mkdirSync(publicDir, { recursive: true });
for (const [name, svg] of Object.entries(files)) {
  writeFileSync(new URL(name, out), svg + "\n");
  writeFileSync(new URL(name, publicDir), svg + "\n");
}

// The Horizon logo as a PNG, from the same geometry, for what doesn't draw SVG. roll-accounts'
// mails linked it (`/brand/horizon-dark.png`) before their banner had the logo on it.
const pngs: Record<string, string> = { "horizon-dark.png": horizonSvg({ color: "#0a0a0a" }) };
for (const [name, svg] of Object.entries(pngs)) {
  const png = new Resvg(svg, { fitTo: { mode: "width", value: 120 } }).render().asPng();
  writeFileSync(new URL(name, out), png);
  writeFileSync(new URL(name, publicDir), png);
}

// Favicon: the Horizon logo (same as the profile picture) on a rounded dark tile.
const inner = horizonSvg().replace(/^<svg[^>]*>|<\/svg>$/g, "");
writeFileSync(
  icon,
  `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><rect width="100" height="100" rx="24" fill="#0a0a0a"/><g fill="#fafafa" transform="translate(50 50) scale(.64) translate(-50 -49.5)">${inner}</g></svg>\n`,
);

// The same for what asks for a PNG by these names: a search result and an old browser (`/favicon.ico`,
// three sizes of it in one file), and an iPhone's home screen, which rounds the corners itself.
const site = new URL("../../../apps/dashboard/public/", import.meta.url);
const draw = (svg: string, size: number) => Buffer.from(new Resvg(svg, { fitTo: { mode: "width", value: size } }).render().asPng());
writeFileSync(new URL("apple-touch-icon.png", site), draw(avatarSvg(), 180));
const sizes = [16, 32, 48].map((size) => ({ size, png: draw(readFileSync(icon, "utf8"), size) }));
const head = Buffer.alloc(6 + 16 * sizes.length);
head.writeUInt16LE(1, 2);
head.writeUInt16LE(sizes.length, 4);
let at = head.length;
sizes.forEach(({ size, png }, i) => {
  const entry = 6 + 16 * i;
  head.writeUInt8(size, entry);
  head.writeUInt8(size, entry + 1);
  head.writeUInt16LE(1, entry + 4);
  head.writeUInt16LE(32, entry + 6);
  head.writeUInt32LE(png.length, entry + 8);
  head.writeUInt32LE(at, entry + 12);
  at += png.length;
});
writeFileSync(new URL("favicon.ico", site), Buffer.concat([head, ...sizes.map((s) => s.png)]));
console.log(`wrote ${Object.keys(files).length} SVG and ${Object.keys(pngs).length} PNG assets + the site's icons`);
