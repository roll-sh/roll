#!/usr/bin/env node
// Every container roll removes takes its anonymous volumes with it: `docker rm -fv`, never a bare
// `docker rm -f`. An image's VOLUME (postgres's data directory, for one) outlives a container
// removed without -v, unnamed and unused; on ai-server ~930 of them, 177 GB of Postgres data
// directories, piled up in a week (2026-12-07). `run --rm` alone doesn't cover it either: a
// forced `rm` of a `--rm` container still leaves them. The Engine API's spelling is `v=1`.
//
//   node scripts/docker-rm-volumes.mjs          lists every removal that keeps them (exit 1)
//   node scripts/docker-rm-volumes.mjs --fix    rewrites them to -fv
//
// It reads tracked files: argv arrays whose first word is "rm" (["rm", "-f", …]) and shell
// lines that run `docker rm -f` (or `docker_ rm -f`, a wrapper). `docker volume rm`,
// `docker buildx rm` and `docker exec … rm -f` remove other things and aren't matched.
import { execFileSync } from "node:child_process";
import { readFileSync, writeFileSync } from "node:fs";

const fix = process.argv.includes("--fix");
// The force flag, when no volumes flag follows it: ["rm", "-f", …] / ["rm", "--force", …].
const array = /(\[\s*"rm",\s*)"(-f|--force)"(?!\s*,\s*"(-v|--volumes)")/g;
// `docker rm -f …` / `docker_ rm -f …` in a script, unless -v or --volumes follows.
const shell = /(\bdocker_? rm )(-f|--force)(?=\s)(?!\s+(-v|--volumes)\b)/g;

const files = execFileSync("git", ["ls-files", "-z", "--", "*.rs", "*.sh", "*.mjs", "*.js", "*.ts", "*.go", "*.py", "*.yml", "*.yaml"], { encoding: "utf8" })
  .split("\0")
  .filter((f) => f && !f.startsWith("vendor/") && f !== "scripts/docker-rm-volumes.mjs");

const found = [];
for (const file of files) {
  let src;
  try {
    src = readFileSync(file, "utf8");
  } catch {
    continue; // deleted in the working tree
  }
  if (!src.includes("rm")) continue;
  const lines = src.split("\n");
  let changed = false;
  for (let i = 0; i < lines.length; i++) {
    const before = lines[i];
    const after = before.replace(array, '$1"-fv"').replace(shell, "$1-fv");
    if (after !== before) {
      found.push(`${file}:${i + 1}: ${before.trim()}`);
      lines[i] = after;
      changed = true;
    }
  }
  if (fix && changed) writeFileSync(file, lines.join("\n"));
}

if (fix) {
  console.log(`docker-rm-volumes: rewrote ${found.length} removals to -fv`);
} else if (found.length) {
  console.error(`A container removed without -v leaves its image's anonymous volumes behind. Use \`rm -fv\` (or run \`node scripts/docker-rm-volumes.mjs --fix\`):\n${found.join("\n")}`);
  process.exit(1);
}
