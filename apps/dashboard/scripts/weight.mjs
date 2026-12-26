// The dashboard's first loads against their budget (weight-budget.json), for the merge gate: builds
// with a manifest, sums the chunks each first load fetches (the entry every page loads; Home's
// route), and fails over budget with the largest chunks, so a pull request that grows them says so.
//   node scripts/weight.mjs            build, measure, check
//   node scripts/weight.mjs --no-build measure the last build
import { execFileSync } from "node:child_process";
import { readFileSync, statSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const client = join(root, "dist/client");
if (!process.argv.includes("--no-build")) execFileSync(join(root, "node_modules/.bin/vite"), ["build", "--manifest", "--logLevel", "error"], { cwd: root, stdio: "inherit" });

const manifest = JSON.parse(readFileSync(join(client, ".vite/manifest.json"), "utf8"));
const budget = JSON.parse(readFileSync(join(root, "weight-budget.json"), "utf8"));
/** The chunks a first load fetches: the entry's static imports, a route's split component's, and those of `more` files. */
function closure(match, more = []) {
  const seen = new Set();
  const walk = (k) => {
    if (seen.has(k)) return;
    seen.add(k);
    for (const i of manifest[k].imports ?? []) walk(i);
  };
  for (const [k, v] of Object.entries(manifest)) if (v.isEntry || (match && match.test(k)) || more.includes(v.file)) walk(k);
  return [...seen].map((k) => ({ file: manifest[k].file, bytes: statSync(join(client, manifest[k].file)).size }));
}
const HOME = /^src\/routes\/dashboard\/index\.tsx\?tsr-split=component$/;
const loads = {
  entry: closure(null),
  home: closure(HOME),
  // And what Home opens by itself right after (chunks.ts, `HOME_OPENS`), then the page of a project, which it loads
  // before one is opened (home-panels.tsx): moving something there makes no visit lighter.
  "home-opened": closure(/^src\/routes\/dashboard\/(index|projects\/\$id)\.tsx\?tsr-split=component$/, JSON.parse(readFileSync(join(client, ".vite/home.json"), "utf8"))),
  // A change's page: what reviewers open most, and public.
  // A repository's page: public, what someone outside the team sees first.
  repo: closure(/^src\/routes\/\$owner\/\$repo\/index\.tsx\?tsr-split=component$/),
  change: closure(/^src\/routes\/\$owner\/\$repo\/changes\/\$number\.tsx\?tsr-split=component$/),
};
/** A file that needs itself, by way of others: what runs first of them may read what isn't there yet. */
function circle() {
  const done = new Set();
  const walk = (k, way) => {
    if (way.includes(k)) return [...way.slice(way.indexOf(k)), k];
    if (done.has(k)) return;
    for (const i of manifest[k].imports ?? []) {
      const found = walk(i, [...way, k]);
      if (found) return found;
    }
    done.add(k);
  };
  for (const k of Object.keys(manifest)) {
    const found = walk(k, []);
    if (found) return found.map((k) => manifest[k].file);
  }
}
let over = false;
for (const [name, chunks] of Object.entries(loads)) {
  const kib = Math.round(chunks.reduce((n, c) => n + c.bytes, 0) / 1024);
  const max = budget[name]?.kib;
  const fine = max === undefined || kib <= max;
  console.log(`${fine ? "ok  " : "OVER"} ${name}: ${kib} KiB of ${max} KiB (${chunks.length} chunks)`);
  if (!fine) {
    over = true;
    for (const c of chunks.sort((a, b) => b.bytes - a.bytes).slice(0, 10)) console.log(`       ${(c.bytes / 1024).toFixed(1).padStart(7)} KiB  ${c.file}`);
  }
}
if (over)
  console.log(
    "\nA first load grew past its budget. Load what only a page or a panel needs with that page (`lazy`, `onDemand`, `import()`),\n" +
      "or import the small module the part lives in. To see what grew by source: `vite build --manifest --sourcemap`, then\n" +
      "docs/dashboard-polish.md, \"Loading\". Raise the budget in weight-budget.json only for weight a person sees on that page.",
  );
const round = circle();
if (round) console.log(`CIRCLE ${round.join(" → ")}\nThese files import each other: the grouping in chunks.ts mustn't lead there ("around").`);
process.exit(over || round ? 1 : 0);
