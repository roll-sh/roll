// Writes what installed apps and roll.sh/download read, from the `latest*.yml` electron-builder
// made: `node scripts/feed.ts <dir with a release's files> <out dir>`.
//
// The feed lives in one rolling release (`desktop-latest`), so its address never changes; the
// files stay in their own version's release (`desktop-v*`), where nothing is ever replaced. So the
// feed names them by their whole URL.
import { mkdirSync, readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const [from, out] = process.argv.slice(2);
if (!from || !out) throw new Error("usage: feed.ts <release files> <out dir>");
const { version } = JSON.parse(readFileSync(new URL("../package.json", import.meta.url), "utf8")) as { version: string };
const base = `https://github.com/roll-sh/roll/releases/download/desktop-v${version}/`;

const names = readdirSync(from);
const feeds = names.filter((n) => /^latest.*\.yml$/.test(n)).sort();
const expected = ["latest-linux-arm64.yml", "latest-linux.yml", "latest-mac.yml", "latest.yml"];
if (feeds.join() !== expected.join()) throw new Error(`expected ${expected.join(", ")}, found ${feeds.join(", ") || "none"}`);

mkdirSync(out, { recursive: true });
for (const feed of feeds) {
  const text = readFileSync(join(from, feed), "utf8");
  if (!text.includes(`version: ${version}\n`)) throw new Error(`${feed} isn't ${version}'s`);
  const whole = text.replace(/^(\s*(?:- )?(?:url|path): )(\S+)$/gm, (_, key: string, file: string) => {
    if (!names.includes(file)) throw new Error(`${feed} names ${file}, which isn't there`);
    return `${key}${base}${file}`;
  });
  writeFileSync(join(out, feed), whole);
}

const files = names
  .filter((n) => /\.(dmg|exe|AppImage|deb|rpm|pacman)$/.test(n))
  .sort()
  .map((name) => ({ name, size: statSync(join(from, name)).size }));
if (files.length !== 12) throw new Error(`expected 12 downloads, found ${files.map((f) => f.name).join(", ")}`);
writeFileSync(join(out, "latest.json"), JSON.stringify({ version, files }, null, 2) + "\n");
console.log(`wrote ${version}'s feed to ${out}`);
