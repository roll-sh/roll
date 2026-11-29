// The dashboard's hashed assets (`/assets/<name>-<hash>.js`) across deploys.
//
// A tab keeps the build it loaded, and loads that build's chunks as it navigates, long after the
// fleet has moved on. So each image carries the assets of the last builds, not just its own
// (`keep`, run by deploy/cloud/Dockerfile's `dashboard-assets` stage), and a name no kept build
// has answers 404 that nothing may cache (`serveAssets`): a miss during a roll must not stick.
//
//   node assets.mjs keep <own dir> <history dir> <commit> [builds]
//     adds <own dir>'s files to <history dir> (its `assets/`, and `builds/<commit>` listing them),
//     then drops the files no list of the newest [builds] (10) builds names
import { copyFile, mkdir, readFile, readdir, rm, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { staticMiddleware } from "srvx/static";

/**
 * How many builds' assets an image carries by default: about five hours of merges. A build is
 * about 19 MB and unchanged chunks are shared, so at most about 190 MB.
 */
export const KEEP_BUILDS = 10;

/** srvx middleware for `/assets/*` from `dir`: cached for good when found, never when not. */
export function serveAssets(dir) {
  const found = staticMiddleware({ dir, maxAge: 31_536_000, immutable: true });
  const missing = () =>
    new Response("no such asset\n", {
      status: 404,
      headers: { "content-type": "text/plain; charset=utf-8", "cache-control": "no-store" },
    });
  return (request) => found(request, missing);
}

/**
 * Add the build `commit`'s files in `own` to the history in `history` (`assets/`, `builds/`), then
 * keep only what the newest `builds` builds name. `builds/ORDER` lists the builds oldest first.
 */
export async function keep(own, history, commit, builds = KEEP_BUILDS) {
  const assets = join(history, "assets");
  const lists = join(history, "builds");
  await mkdir(assets, { recursive: true });
  await mkdir(lists, { recursive: true });
  const mine = (await readdir(own)).sort();
  for (const name of mine) await copyFile(join(own, name), join(assets, name));
  await writeFile(join(lists, commit), mine.join("\n") + "\n");
  const order = (await readText(join(lists, "ORDER"))).split("\n").filter((c) => c && c !== commit);
  order.push(commit);
  const kept = order.slice(-builds);
  for (const gone of order.slice(0, -builds)) await rm(join(lists, gone), { force: true });
  await writeFile(join(lists, "ORDER"), kept.join("\n") + "\n");
  const wanted = new Set();
  for (const c of kept) for (const name of (await readText(join(lists, c))).split("\n")) if (name) wanted.add(name);
  for (const name of await readdir(assets)) if (!wanted.has(name)) await rm(join(assets, name), { force: true });
  return { builds: kept.length, files: wanted.size };
}

async function readText(path) {
  try {
    return await readFile(path, "utf8");
  } catch (e) {
    if (e.code === "ENOENT") return "";
    throw e;
  }
}

if (process.argv[1] === fileURLToPath(import.meta.url) && process.argv[2] === "keep") {
  const [own, history, commit, builds] = process.argv.slice(3);
  if (!own || !history || !commit) {
    console.error("usage: node assets.mjs keep <own dir> <history dir> <commit> [builds]");
    process.exit(2);
  }
  const r = await keep(own, history, commit, builds ? Number(builds) : KEEP_BUILDS);
  console.log(`dashboard assets: ${r.files} files from the last ${r.builds} builds`);
}
