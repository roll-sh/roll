/**
 * A function from the dashboard (docs/apps/README.md, "Functions from the dashboard"; Railway
 * Functions, Cloud Run's inline editor): an upload service whose tree is a few text files,
 * `index.ts` at its root, built by the `functions` builder. Its editor saves by uploading them as
 * `roll up` would (`lib/bundle.ts`, `…/deploys`); rolld holds every upload to the same bounds.
 */
import { appsApi, type Deployment, type Service } from "./apps-api";
import { gzip, tarBundle } from "./bundle";

/** The most files a function holds, and the most bytes of one (rolld's `function::MAX_FILES`, `MAX_FILE_BYTES`). */
export const MAX_FILES = 20;
export const MAX_FILE_BYTES = 256 << 10;
/** The file it runs, the first of these at its root. */
export const ENTRIES = ["index.ts", "index.mts", "index.js", "index.mjs", "index.cjs"];

export interface FunctionFile {
  path: string;
  text: string;
}

/** A new function's file: answers every path. */
export const STARTER: FunctionFile[] = [
  {
    path: "index.ts",
    text: `// Answers every request to this service. Keys and settings go in its variables (process.env).
export default async (request: Request): Promise<Response> => {
  const url = new URL(request.url);
  return Response.json({ hello: "world", path: url.pathname });
};
`,
  },
];

/** A function on a schedule's file: each run calls it once (GET /) and ends with its answer. */
export const SCHEDULED: FunctionFile[] = [
  {
    path: "index.ts",
    text: `// Runs on its schedule: each run calls this once and ends; a 4xx or 5xx (or a throw) fails the run.
export default async (): Promise<Response> => {
  console.log("ran at", new Date().toISOString());
  return new Response("ok");
};
`,
  },
];

/** Why this isn't a schedule rolld takes (five cron fields, or @hourly, @daily…), or null; rolld checks the fields themselves. */
export function scheduleProblem(schedule: string): string | null {
  const s = schedule.trim();
  return /^@(yearly|annually|monthly|weekly|daily|midnight|hourly)$/.test(s) || /^\S+(\s+\S+){4}$/.test(s) ? null : "a schedule is five cron fields (minute hour day month weekday), or @hourly, @daily…";
}

const enc = new TextEncoder();
const PART = /^[A-Za-z0-9_][A-Za-z0-9_.-]*$/;

/** Why a file can't have this name (a plain relative path, never a `.env` or key file), or null. */
export function nameProblem(path: string): string | null {
  const parts = path.split("/");
  if (!path || path.length > 200 || !parts.every((p) => PART.test(p) && p !== "." && p !== "..")) return "a name is letters, digits, _ . and -, in folders by /";
  const name = parts[parts.length - 1]!.toLowerCase();
  if (/\.(pem|key|p12|pfx)$/.test(name) || /^\.?env(\.|$)/.test(name) || /^\.(npmrc|netrc)$/.test(name)) return `${path} is named as a secret's: put its values in Variables`;
  if (parts[0] === "api" || (parts[0] === "netlify" && parts[1] === "functions")) return "api/ and netlify/functions/ are a static site's functions";
  return null;
}

/** Why these files aren't a function rolld takes (as `crates/apps-control/src/function.rs` says), or null. */
export function functionProblem(files: FunctionFile[]): string | null {
  if (files.length > MAX_FILES) return `a function is at most ${MAX_FILES} files`;
  const seen = new Set<string>();
  for (const f of files) {
    const bad = nameProblem(f.path);
    if (bad) return bad;
    if (seen.has(f.path)) return `${f.path} is there twice`;
    seen.add(f.path);
    if (enc.encode(f.text).length > MAX_FILE_BYTES) return `${f.path} is over ${MAX_FILE_BYTES >> 10} KiB`;
  }
  if (!files.some((f) => ENTRIES.includes(f.path))) return "a function runs index.ts (or index.js) at its root";
  return null;
}

/** Node's own modules: imported bare (`fs`, `node:fs`), never installed. */
const BUILTIN = new Set(
  "assert async_hooks buffer child_process cluster console constants crypto dgram diagnostics_channel dns domain events fs http http2 https inspector module net os path perf_hooks process punycode querystring readline repl sqlite stream string_decoder sys test timers tls trace_events tty url util v8 vm wasi worker_threads zlib".split(" "),
);
const SPECIFIER = /(?:^|[^\w$.])(?:import|export)\s+(type\s+)?(?:[\w$*{}\s,]+?\s+from\s+)?["']([^"'\n]+)["']|(?:^|[^\w$.])(?:import|require)\s*\(\s*["']([^"'\n]+)["']\s*\)/gm;
const PACKAGE = /^(?:@[a-z0-9][a-z0-9._~-]*\/)?[a-z0-9][a-z0-9._~-]*$/;
/** At most this many packages are written for a function's imports. */
const MAX_IMPORTS = 50;

/** The npm packages a file imports bare (`zod`, `@hono/node-server` from `@hono/node-server/x`): never a relative path, a URL, a type-only import or Node's own. */
export function importsOf(text: string): string[] {
  const found = new Set<string>();
  for (const m of text.matchAll(SPECIFIER)) {
    if (m[1]) continue;
    const spec = (m[2] ?? m[3])!;
    if (/^[./]/.test(spec) || /^[a-z][a-z0-9+.-]*:/i.test(spec)) continue;
    const parts = spec.split("/");
    const name = spec.startsWith("@") ? parts.slice(0, 2).join("/") : parts[0]!;
    if (!BUILTIN.has(name) && PACKAGE.test(name) && name.length <= 214) found.add(name);
  }
  return [...found].sort();
}

/** The mark on a package.json the editor writes: kept in step with the imports while it's there (`crates/apps-build/src/functions.rs` says so in the build log). */
const WRITTEN = { written: "imports" };

/**
 * Its files with a package.json for the packages they import, when it has none or only one the
 * editor wrote (each at "latest", a version already there kept): the files as they were when
 * nothing is imported, or it has a package.json of its own.
 */
export function withImports(files: FunctionFile[]): FunctionFile[] {
  const pkg = files.find((f) => f.path === "package.json");
  let had: Record<string, string> = {};
  if (pkg) {
    try {
      const j = JSON.parse(pkg.text) as { roll?: { written?: string }; dependencies?: Record<string, string> };
      if (j.roll?.written !== WRITTEN.written) return files;
      had = j.dependencies ?? {};
    } catch {
      return files;
    }
  }
  const names = [...new Set(files.filter((f) => /\.[cm]?[jt]s$/.test(f.path)).flatMap((f) => importsOf(f.text)))].sort().slice(0, MAX_IMPORTS);
  if (!names.length) return pkg ? files.filter((f) => f !== pkg) : files;
  const dependencies = Object.fromEntries(names.map((n) => [n, typeof had[n] === "string" ? had[n] : "latest"]));
  const text = `${JSON.stringify({ private: true, type: "module", roll: WRITTEN, dependencies }, null, 2)}\n`;
  if (pkg?.text === text) return files;
  return pkg ? files.map((f) => (f === pkg ? { ...f, text } : f)) : [...files, { path: "package.json", text }];
}

/** Its files as the bundle `roll up` sends. */
export async function functionBundle(files: FunctionFile[]): Promise<Blob> {
  return gzip(tarBundle(files.map((f) => ({ path: f.path, data: enc.encode(f.text) }))));
}

/** Save: the files (a package.json written for their imports: {@link withImports}) uploaded to `env` and deployed; refused first when they aren't a function. The files as sent. */
export async function deployFunction(service: string, env: string, files: FunctionFile[], message = "Saved in the editor", past = false): Promise<{ deployment: Deployment; files: FunctionFile[] }> {
  const sent = withImports(files);
  const bad = functionProblem(sent);
  if (bad) throw new Error(bad);
  return { deployment: await appsApi.uploadDeploy(service, env, await functionBundle(sent), message, past), files: sent };
}

/** New → Function: an upload service built by the functions builder, its first files deployed to production, joined to `links` from its first start; with `schedule` (five cron fields) a cron service whose runs call it once. */
export async function makeFunction(project: string, name: string, files: FunctionFile[], spot?: { x: number; y: number }, schedule?: string, links?: Service["links"]): Promise<{ service: Service; deployment: Deployment }> {
  const bad = functionProblem(files);
  if (bad) throw new Error(bad);
  const run = schedule ? { type: "cron" as const, schedule } : { port: 8080 };
  const service = await appsApi.create({ project, name, source: { kind: "upload", function: true }, build: { builder: "functions" }, run, ...(links?.length && { links }), ...spot });
  return { service, deployment: (await deployFunction(service.id, "production", files, "Made in the dashboard")).deployment };
}

/** "Send a request"'s headers, one `Name: value` a line (blank lines skipped), or why not. */
export function parseHeaders(text: string): Record<string, string> | string {
  const out: Record<string, string> = {};
  for (const line of text.split("\n")) {
    if (!line.trim()) continue;
    const at = line.indexOf(":");
    const name = at > 0 ? line.slice(0, at).trim() : "";
    if (!/^[!#$%&'*+.^_`|~0-9A-Za-z-]+$/.test(name)) return `"${line.trim()}" isn't Name: value`;
    out[name] = line.slice(at + 1).trim();
  }
  return out;
}

/** An answer's body as the panel shows it: JSON indented when it says it's JSON and came whole, else as it came. */
export function shownBody(headers: Record<string, string>, body: string, truncated: boolean): string {
  if (truncated || !/\bjson\b/i.test(headers["content-type"] ?? "")) return body;
  try {
    return JSON.stringify(JSON.parse(body), null, 2);
  } catch {
    return body;
  }
}
