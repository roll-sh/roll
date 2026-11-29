import { readdirSync, readFileSync } from "node:fs";
import { join, relative } from "node:path";
import { fileURLToPath } from "node:url";
import { expect, it } from "vitest";

/**
 * Pages load one way (docs/dashboard-polish.md, "Loading"): a skeleton in the content's place,
 * `Connecting` or `Loaded` from components/, never a page's own "Loading …" line. This finds a
 * new one with the same patterns `scripts/loading-codemod.py` rewrites: a <p> or <div> whose
 * whole content is a loading line. Buttons ("Load more"), <option>s and lines that mix in an
 * error aren't matched.
 */
const TEXT = String.raw`((?:Loading|Reading|Looking)(?: [A-Za-z' ]+)?…)`;
const PATTERNS = [
  new RegExp(String.raw`<(p|div) className="([^"]*)">\s*<span className="shimmer">` + TEXT + String.raw`</span>\s*</\1>`, "g"),
  new RegExp(String.raw`<(p|div) className="([^"]*)">\s*` + TEXT + String.raw`\s*</\1>`, "g"),
];

/**
 * Lines that were already there when this check came in, so it never turns red for work that
 * predates it: `file: words`. Remove an entry once its line is gone.
 */
const ALLOWED = new Set([
  // #1211 (roll search's health alerts) was open with this line when the check landed.
  "search/performance.tsx: Loading metrics…",
  // The same PR's slow log, written before the check learned "Reading …" lines (2026-11-29).
  "search/performance.tsx: Reading the slow log…",
]);

const root = fileURLToPath(new URL("../components", import.meta.url));

function* tsx(dir: string): Generator<string> {
  for (const e of readdirSync(dir, { withFileTypes: true })) {
    const p = join(dir, e.name);
    if (e.isDirectory()) yield* tsx(p);
    else if (e.name.endsWith(".tsx") && !e.name.includes(".test.")) yield p;
  }
}

it("no page writes its own loading line (use the shared skeleton)", () => {
  const found: string[] = [];
  for (const file of tsx(root)) {
    const src = readFileSync(file, "utf8");
    for (const re of PATTERNS) for (const m of src.matchAll(re)) found.push(`${relative(root, file)}: ${m[3]}`);
  }
  const added = found.filter((f) => !ALLOWED.has(f));
  expect(
    added,
    `A page's own loading line. Show the content's place instead: <Connecting shape="lines" label="…" /> or <Loaded> from components/ (docs/dashboard-polish.md, "Loading"). ` +
      "`python3 apps/dashboard/scripts/loading-codemod.py apps/dashboard/src/components --write` rewrites these for you.",
  ).toEqual([]);
});
