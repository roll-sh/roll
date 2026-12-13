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

/** Its files as the bundle `roll up` sends. */
export async function functionBundle(files: FunctionFile[]): Promise<Blob> {
  return gzip(tarBundle(files.map((f) => ({ path: f.path, data: enc.encode(f.text) }))));
}

/** Save: the files uploaded to `env` and deployed (refused first when they aren't a function). */
export async function deployFunction(service: string, env: string, files: FunctionFile[], message = "Saved in the editor"): Promise<Deployment> {
  const bad = functionProblem(files);
  if (bad) throw new Error(bad);
  return appsApi.uploadDeploy(service, env, await functionBundle(files), message);
}

/** New → Function: an upload service built by the functions builder, its first files deployed to production. */
export async function makeFunction(project: string, name: string, files: FunctionFile[], spot?: { x: number; y: number }): Promise<{ service: Service; deployment: Deployment }> {
  const bad = functionProblem(files);
  if (bad) throw new Error(bad);
  const service = await appsApi.create({ project, name, source: { kind: "upload", function: true }, build: { builder: "functions" }, run: { port: 8080 }, ...spot });
  return { service, deployment: await deployFunction(service.id, "production", files, "Made in the dashboard") };
}
