// The dashboard's hashed assets (`/assets/<name>-<hash>.js`) across deploys.
//
// A tab keeps the build it loaded, and loads that build's chunks as it navigates, long after the
// fleet has moved on. So each image carries the assets of the last builds, not just its own
// (`keep`, run by deploy/cloud/Dockerfile's `dashboard-assets` stage), and a name no kept build
// has answers 404 that nothing may cache (`serveAssets`): a miss during a roll must not stick.
//
// The other way round, a page of the new build whose chunks land on a node still on the old one,
// no image can carry: that build didn't exist yet. So a deploy uploads each build's own assets to
// the stack's bucket before anything rolls (deploy/cloud/deploy.sh), and a local miss is fetched
// from there (`fromBucket`): that one object, with the node's own credentials, and cached for good
// only when it was found.
//
//   node assets.mjs keep <own dir> <history dir> <commit> [builds]
//     adds <own dir>'s files to <history dir> (its `assets/`, and `builds/<commit>` listing them),
//     then drops the files no list of the newest [builds] (10) builds names
import { createHash, createHmac } from "node:crypto";
import { copyFile, mkdir, readFile, readdir, rm, writeFile } from "node:fs/promises";
import { extname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { staticMiddleware } from "srvx/static";

/**
 * How many builds' assets an image carries by default: about five hours of merges. A build is
 * about 19 MB and unchanged chunks are shared, so at most about 190 MB.
 */
export const KEEP_BUILDS = 10;

const FOR_GOOD = "max-age=31536000, immutable";

/** An answer nothing may cache: a miss, or the bucket not answering. */
function uncached(status, text) {
  return new Response(text, { status, headers: { "content-type": "text/plain; charset=utf-8", "cache-control": "no-store" } });
}

/**
 * srvx middleware for `/assets/*` from `dir`: cached for good when found, never when not. A name
 * `dir` doesn't have goes to `fallback` (`fromBucket`) when there is one.
 */
export function serveAssets(dir, fallback) {
  const found = staticMiddleware({ dir, maxAge: 31_536_000, immutable: true });
  const missing = async (request) => (fallback && (await fallback(request))) || uncached(404, "no such asset\n");
  return (request) => found(request, () => missing(request));
}

/** Types of files in public/ that srvx's table doesn't know (`curl roll.sh/install.sh | sh`). */
const FILE_TYPES = { ".sh": "application/x-sh", ".md": "text/markdown; charset=utf-8" };

/**
 * srvx middleware for the files of public/. A missing type is set on the answer itself: a new
 * Response around its body can close the file's stream twice, which Node (24.24) throws for outside
 * any request, and the whole server goes down with it.
 */
export function serveFiles(dir) {
  const found = staticMiddleware({ dir });
  return async (request, next) => {
    const res = await found(request, next);
    const type = FILE_TYPES[extname(new URL(request.url).pathname)];
    if (type && res.headers.get("content-type") === "application/octet-stream") res.headers.set("content-type", type);
    return res;
  };
}

/** What Vite writes under `/assets/`: one flat directory of hashed names. Anything else is a miss. */
const ASSET = /^\/assets\/([A-Za-z0-9][A-Za-z0-9._-]{0,199})$/;
/** Types by extension, as srvx gives the local copies: a module script or a stylesheet is refused under any other. */
const TYPES = {
  ".js": "text/javascript",
  ".mjs": "text/javascript",
  ".css": "text/css",
  ".json": "application/json",
  ".wasm": "application/wasm",
  ".svg": "image/svg+xml",
  ".png": "image/png",
  ".jpg": "image/jpeg",
  ".webp": "image/webp",
  ".avif": "image/avif",
  ".woff": "font/woff",
  ".woff2": "font/woff2",
};
/** The largest asset the bucket may answer with (the biggest chunk is about 2 MB). */
const MAX_ASSET = 32 * 1024 * 1024;
/** Fetches from the bucket at once; past this a miss is answered without asking it. */
const MAX_IN_FLIGHT = 32;

/**
 * The fallback for `serveAssets`: a local miss fetched from `s3://<bucket>/<prefix><name>`, where
 * deploy.sh uploads every build's own assets before it rolls. One signed GET (or HEAD) of that one
 * object; its body streams through, never buffered. Found: cached for good, like a local copy.
 * Not there: null (the caller's no-store 404). The bucket failing or slow: a 502 nothing caches.
 *
 * `env` is the process's (ROLL_DASHBOARD_ASSETS_BUCKET, ROLL_DASHBOARD_ASSETS_PREFIX, AWS_REGION and
 * the AWS credentials the container has); `fetch` and `now` are for tests. Null without a bucket:
 * a miss is then a 404, as on a single machine.
 *
 * @param {Record<string, string | undefined>} [env]
 * @param {{ fetch?: (url: string, init: { method?: string, headers?: Record<string, string>, signal?: AbortSignal }) => Promise<Response>, now?: () => number, timeoutMs?: number }} [options]
 * @returns {((request: Request) => Promise<Response | null>) | null}
 */
export function fromBucket(env = process.env, { fetch = globalThis.fetch, now = () => Date.now(), timeoutMs = 5000 } = {}) {
  const bucket = env.ROLL_DASHBOARD_ASSETS_BUCKET;
  if (!bucket) return null;
  const region = env.AWS_REGION || env.AWS_DEFAULT_REGION || "us-east-1";
  const prefix = env.ROLL_DASHBOARD_ASSETS_PREFIX ?? "dashboard/assets/";
  if (!/^[A-Za-z0-9._/-]*$/.test(prefix)) throw new Error(`ROLL_DASHBOARD_ASSETS_PREFIX: ${prefix} isn't a plain key prefix`);
  const host = `${bucket}.s3.${region}.amazonaws.com`;
  const credentials = awsCredentials(env, fetch, now);
  let inFlight = 0;
  let deniedSaid = 0;

  return async (request) => {
    if (request.method !== "GET" && request.method !== "HEAD") return null;
    const name = ASSET.exec(new URL(request.url).pathname)?.[1];
    if (!name) return null;
    if (inFlight >= MAX_IN_FLIGHT) return uncached(503, "busy\n");
    inFlight++;
    try {
      const path = `/${prefix}${name}`;
      const headers = sign({ method: request.method, host, path, region, service: "s3", credentials: await credentials(), date: new Date(now()) });
      const res = await fetch(`https://${host}${path}`, { method: request.method, headers, signal: AbortSignal.timeout(timeoutMs) });
      if (res.status === 404 || res.status === 403) {
        await res.body?.cancel();
        // The node's role has s3:ListBucket, so a missing key is a 404: a 403 is the role not
        // reaching the prefix, said once a minute.
        if (res.status === 403 && now() - deniedSaid > 60_000) {
          deniedSaid = now();
          console.error(JSON.stringify({ event: "dashboard_asset_bucket", name, status: 403 }));
        }
        return null;
      }
      const size = Number(res.headers.get("content-length") ?? NaN);
      if (res.status !== 200 || !(size <= MAX_ASSET)) {
        await res.body?.cancel();
        console.error(JSON.stringify({ event: "dashboard_asset_bucket", name, status: res.status, size: Number.isFinite(size) ? size : null }));
        return uncached(502, "the asset store didn't answer\n");
      }
      return new Response(request.method === "HEAD" ? null : res.body, {
        status: 200,
        headers: {
          "content-type": TYPES[extname(name)] ?? res.headers.get("content-type") ?? "application/octet-stream",
          "content-length": String(size),
          "cache-control": FOR_GOOD,
          // Where it came from, for whoever reads a roll's 404s.
          "x-roll-asset": "bucket",
        },
      });
    } catch (e) {
      console.error(JSON.stringify({ event: "dashboard_asset_bucket", name, error: String(e?.message ?? e).slice(0, 200) }));
      return uncached(502, "the asset store didn't answer\n");
    } finally {
      inFlight--;
    }
  };
}

/**
 * The container's AWS credentials, kept until five minutes before they expire: the environment's
 * keys, or ECS's credentials endpoint for the task's role (AWS_CONTAINER_CREDENTIALS_RELATIVE_URI or
 * _FULL_URI, with AWS_CONTAINER_AUTHORIZATION_TOKEN[_FILE] when it asks for one).
 */
function awsCredentials(env, fetch, now) {
  if (env.AWS_ACCESS_KEY_ID && env.AWS_SECRET_ACCESS_KEY) {
    const fixed = { accessKeyId: env.AWS_ACCESS_KEY_ID, secretAccessKey: env.AWS_SECRET_ACCESS_KEY, sessionToken: env.AWS_SESSION_TOKEN };
    return async () => fixed;
  }
  const url = env.AWS_CONTAINER_CREDENTIALS_RELATIVE_URI
    ? `http://169.254.170.2${env.AWS_CONTAINER_CREDENTIALS_RELATIVE_URI}`
    : env.AWS_CONTAINER_CREDENTIALS_FULL_URI;
  if (!url) return async () => Promise.reject(new Error("no AWS credentials for the asset bucket"));
  let held = null;
  let pending = null;
  const load = async () => {
    const headers = {};
    const token = env.AWS_CONTAINER_AUTHORIZATION_TOKEN || (env.AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE && (await readFile(env.AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE, "utf8")).trim());
    if (token) headers.authorization = token;
    const res = await fetch(url, { headers, signal: AbortSignal.timeout(2000) });
    if (!res.ok) throw new Error(`credentials endpoint: ${res.status}`);
    const c = await res.json();
    if (!c.AccessKeyId || !c.SecretAccessKey) throw new Error("credentials endpoint: no keys");
    return { accessKeyId: c.AccessKeyId, secretAccessKey: c.SecretAccessKey, sessionToken: c.Token, expires: c.Expiration ? Date.parse(c.Expiration) : Infinity };
  };
  return async () => {
    if (held && now() < held.expires - 5 * 60_000) return held;
    pending ??= load().finally(() => (pending = null));
    return (held = await pending);
  };
}

const sha256 = (data) => createHash("sha256").update(data).digest("hex");
const hmac = (key, data) => createHmac("sha256", key).update(data).digest();

/**
 * AWS Signature Version 4 headers for a request with no body and no query: `host`, `x-amz-date`,
 * `x-amz-content-sha256`, the session token if any, `authorization`, plus whatever is in `extra`
 * (signed too). `path` must already be in its canonical form (plain key characters only).
 *
 * @returns {Record<string, string>}
 */
export function sign({ method, host, path, region, service, credentials, date, payload = "UNSIGNED-PAYLOAD", extra = {} }) {
  const stamp = date.toISOString().replace(/[-:]|\.\d{3}/g, "");
  const day = stamp.slice(0, 8);
  const headers = { ...lower(extra), host, "x-amz-content-sha256": payload, "x-amz-date": stamp };
  if (credentials.sessionToken) headers["x-amz-security-token"] = credentials.sessionToken;
  const names = Object.keys(headers).sort();
  const canonical = [method, path, "", ...names.map((n) => `${n}:${String(headers[n]).trim()}`), "", names.join(";"), payload].join("\n");
  const scope = `${day}/${region}/${service}/aws4_request`;
  const toSign = ["AWS4-HMAC-SHA256", stamp, scope, sha256(canonical)].join("\n");
  const key = hmac(hmac(hmac(hmac(`AWS4${credentials.secretAccessKey}`, day), region), service), "aws4_request");
  const signature = createHmac("sha256", key).update(toSign).digest("hex");
  headers.authorization = `AWS4-HMAC-SHA256 Credential=${credentials.accessKeyId}/${scope}, SignedHeaders=${names.join(";")}, Signature=${signature}`;
  delete headers.host;
  return headers;
}

function lower(headers) {
  return Object.fromEntries(Object.entries(headers).map(([k, v]) => [k.toLowerCase(), v]));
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
