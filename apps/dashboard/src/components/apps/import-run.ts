import { appsApi, isPending, type ImportFile, type Link, type ProjectImport, type Run, type Service, type Source } from "@/lib/apps-api";
import { accessKnown, type FileAccess } from "@/lib/linkable";
import { looksSecret } from "@/lib/secret-names";
import { canDo, workspaceApi, type WorkspaceProject } from "@/lib/workspace-api";
import { manages } from "@/lib/workspace-members";
import { redisApi } from "@/lib/redis-api";
import { nosqlApi } from "@/lib/nosql-api";
import { searchApi } from "@/lib/search-api";
import { api, streams } from "@/lib/roll-api";
import { storageApi } from "@/lib/storage-api";
import { service as serviceView, spotNear } from "@/lib/workspace-resources";
import { PlaceError, workspace } from "@/lib/workspace-store";

type Db = ProjectImport["databases"][string]["kind"];

/** One line of what an import does, as `roll up --all` prints it: `+` made, `=` there, `~`
 *  changed, `↑` deployed, `!` stops it. */
export type ImportStep =
  | { op: "make-db"; kind: Db; name: string }
  | { op: "have-db"; kind: Db; name: string }
  | { op: "make-service"; name: string; from: string; upload: boolean }
  | { op: "have-service"; name: string; from: string }
  | { op: "link"; service: string; db: string; access?: FileAccess }
  | { op: "settings"; service: string; keys: string[] }
  | { op: "deploy"; service: string }
  | { op: "environment"; service: string; env: string; make: boolean }
  | { op: "conflict"; service: string; text: string }
  | { op: "note"; service: string; text: string };

/** What's there: the project's services by name (with their links), its databases by kind and name. */
export interface ImportHave {
  services: Map<string, { service: Service; links: Link[] }>;
  dbs: Map<string, string>;
  /** What an app may do in a bucket that's made for it, as far as this person may give it. None on a server that doesn't keep reading and writing apart. */
  newBucket?: FileAccess;
}

const dbKey = (kind: string, name: string) => `${kind}:${name}`;
/** What an app that isn't connected yet may do in a bucket: what the file says, or everything in one that's made for it and only reading in one that's here. */
const accessOf = (imp: ProjectImport, have: ImportHave, l: { kind: string; name: string }) =>
  l.kind === "bucket" ? (imp.databases[l.name]?.access ?? (have.newBucket && have.dbs.has(dbKey(l.kind, l.name)) ? "read" : have.newBucket)) : undefined;
/** Connects `service` to it. An app that may not write in the bucket made for it, because this person can't let it, says so and who can. */
function linkSteps(imp: ProjectImport, have: ImportHave, service: string, l: { kind: string; name: string }, access = accessOf(imp, have, l)): ImportStep[] {
  const held = l.kind === "bucket" && have.newBucket === "read" && !have.dbs.has(dbKey(l.kind, l.name)) && !imp.databases[l.name]?.access;
  return [{ op: "link", service, db: l.name, access }, ...(held ? [{ op: "note" as const, service, text: `only reads files in ${l.name}. An admin of this project can let it add and delete them` }] : [])];
}
/** `postgres database db`, `bucket uploads`, `stream events`. */
const dbLabel = (kind: string) => (kind === "bucket" || kind === "stream" ? kind : `${kind} database`);
const comes: Record<Service["source"]["kind"], string> = { repo: "comes from a repository", git: "comes from a Git link", image: "runs an image", upload: "was uploaded" };

/** Equal as JSON values, whatever their keys' order. */
function same(a: unknown, b: unknown): boolean {
  if (a === b) return true;
  if (typeof a !== "object" || typeof b !== "object" || a === null || b === null) return false;
  if (Array.isArray(a) !== Array.isArray(b)) return false;
  const ka = Object.keys(a);
  const kb = Object.keys(b);
  return ka.length === kb.length && ka.every((k) => same((a as Record<string, unknown>)[k], (b as Record<string, unknown>)[k]));
}

function fromLabel(source: ProjectImport["apps"][string]["source"] | Service["source"]) {
  if (source.kind === "repo") return `repo ${source.repo}${source.root ? ` at ${source.root}` : ""}`;
  if (source.kind === "image") return `image ${source.image}`;
  if (source.kind === "git") return `${source.url}${source.root ? ` at ${source.root}` : ""}`;
  return "root" in source ? `from ${source.root}` : "uploaded";
}

/** The file's apps with each leader before those that go live after it (`run.release_after`
 *  names a service made already, as the API asks), else in the file's order. */
function inReleaseOrder<A extends { run: Partial<Run> }>(apps: Record<string, A>): [string, A][] {
  const all = Object.entries(apps);
  const out: [string, A][] = [];
  const made = (n: string) => out.some(([m]) => m === n);
  while (out.length < all.length) {
    const before = out.length;
    for (const [n, a] of all) {
      const leader = a.run.release_after;
      if (!made(n) && (!leader || made(leader) || !(leader in apps))) out.push([n, a]);
    }
    // A cycle (the file's check refuses one): the rest as they come.
    if (out.length === before) for (const e of all) if (!made(e[0])) out.push(e);
  }
  return out;
}

/** What importing `imp` into a project that has `have` does, in order: databases, then each
 *  service with its links, settings and deploy. Names are matched, so importing again only does
 *  what changed; nothing is ever deleted. A service of another kind of source stops it. */
export function planImport(imp: ProjectImport, have: ImportHave): ImportStep[] {
  const out: ImportStep[] = [];
  for (const [name, d] of Object.entries(imp.databases)) out.push({ op: have.dbs.has(dbKey(d.kind, name)) ? "have-db" : "make-db", kind: d.kind, name });
  for (const [name, a] of Object.entries(imp.apps)) {
    const there = have.services.get(name);
    const from = fromLabel(a.source);
    if (!there) {
      out.push({ op: "make-service", name, from, upload: a.source.kind === "upload" });
      for (const l of a.links) out.push(...linkSteps(imp, have, name, l));
      for (const env of Object.keys(a.environments ?? {})) out.push({ op: "environment", service: name, env, make: true });
      continue;
    }
    // A link's target: a database by its name, or another app of the project.
    if (there.service.source.kind !== a.source.kind) {
      out.push({ op: "conflict", service: name, text: `${name} is already here and ${comes[there.service.source.kind]}. Rename it in the file, or leave it out` });
      continue;
    }
    out.push({ op: "have-service", name, from: fromLabel(there.service.source) });
    // A repo or root that differs isn't changed by an import (Settings changes it): said, not done.
    if (a.source.kind === "repo" && there.service.source.kind === "repo" && (a.source.repo !== there.service.source.repo || (a.source.root ?? "") !== (there.service.source.root ?? "")))
      out.push({ op: "note", service: name, text: `the file says ${from}; its source stays (Settings changes it)` });
    for (const l of a.links) {
      const ref = l.kind === "service" ? have.services.get(l.name)?.service.id : have.dbs.get(dbKey(l.kind, l.name));
      const has = there.links.find((x) => x.kind === l.kind && x.ref === ref);
      const { access } = (l.kind !== "service" && imp.databases[l.name]) || {};
      if (!ref || !has || (access && has.access && has.access !== access)) out.push(...linkSteps(imp, have, name, l, has ? access : undefined));
      // Its key ends as it's linked again. A server that doesn't keep the two apart says nothing of `has.access`.
      if (has?.access === "write" && access === "read" && there.service.environments.some((e) => !e.ephemeral && (e.active || (e.latest && isPending(e.latest.status)))))
        out.push({ op: "note", service: name, text: `the running app is without the bucket ${l.name} until its next deploy` });
    }
    const run = there.service.run as unknown as Record<string, unknown>;
    const keys = Object.entries(a.run).filter(([k, v]) => !same(run[k], v)).map(([k]) => k);
    if (keys.length) out.push({ op: "settings", service: name, keys });
    if (a.source.kind === "image" && there.service.source.kind === "image" && there.service.source.image !== a.source.image) out.push({ op: "deploy", service: name });
    // Its environments: made when missing, else brought to the file's branch and run settings.
    for (const env of Object.keys(a.environments ?? {})) out.push({ op: "environment", service: name, env, make: !there.service.environments.some((e) => e.name === env) });
  }
  return out;
}

export function stepLine(s: ImportStep): { mark: string; text: string } {
  switch (s.op) {
    case "make-db":
      return { mark: "+", text: `${dbLabel(s.kind)} ${s.name}` };
    case "have-db":
      return { mark: "=", text: `${dbLabel(s.kind)} ${s.name}` };
    case "make-service":
      return { mark: "+", text: `service ${s.name} (${s.from})${s.upload ? ": roll up --all uploads its code" : ""}` };
    case "have-service":
      return { mark: "=", text: `service ${s.name} (${s.from})` };
    case "link":
      return { mark: "~", text: `link ${s.service} to ${s.db}${s.access ? ` (${s.access === "read" ? "reads" : "reads, adds and deletes"} files)` : ""}` };
    case "settings":
      return { mark: "~", text: `settings ${s.service} (${s.keys.join(", ")})` };
    case "deploy":
      return { mark: "↑", text: `deploy ${s.service}` };
    case "environment":
      return { mark: s.make ? "+" : "~", text: `environment ${s.env} of ${s.service}` };
    case "conflict":
      return { mark: "!", text: s.text };
    case "note":
      return { mark: "·", text: `${s.service}: ${s.text}` };
  }
}

/** A roll.toml (with `[apps]`), a Compose file, or another platform's (Render's render.yaml,
 *  fly.toml, railway.json or .toml, Heroku's app.json), by its name; read by rolld. */
export function fileOf(text: string, filename: string): ImportFile {
  const base = filename.split(/[\\/]/).pop()?.toLowerCase() ?? "";
  if (/^render\.ya?ml$/.test(base)) return { render: text };
  if (base === "fly.toml") return { fly: text };
  if (base === "railway.json" || base === "railway.toml") return { railway: text };
  if (base === "app.json") return { heroku: text };
  if (/\.toml$/i.test(filename) || (!/\.ya?ml$/i.test(filename) && /^\s*\[(apps|databases)[.\]]/m.test(text))) return { roll_toml: text };
  return { compose: text };
}

/** A service's environments as the file says: each put (made, or its branch and run settings
 *  set again), and a new one's variables set as they are. */
async function applyEnvironments(id: string, envs: ProjectImport["apps"][string]["environments"], have: Set<string>, step: (s: string) => void) {
  for (const [env, e] of Object.entries(envs ?? {})) {
    step(`Setting up ${env}…`);
    await appsApi.putEnvironment(id, env, { ...(e.branch ? { branch: e.branch } : {}), ...(Object.keys(e.run).length ? { run: e.run } : {}) });
    if (!have.has(env) && Object.keys(e.variables).length) await appsApi.setVariables(id, env, { set: e.variables });
  }
}

/** 32 random bytes in hex: a `generate = "secret"` variable, made here, once. */
export function secretValue(): string {
  const b = new Uint8Array(32);
  crypto.getRandomValues(b);
  return Array.from(b, (x) => x.toString(16).padStart(2, "0")).join("");
}

/** A new service's variables: the file's values, its secrets made, its questions' answers. */
export function variablesFor(app: ProjectImport["apps"][string], answers: Record<string, string>, made: () => string = secretValue): Record<string, string> {
  const out: Record<string, string> = { ...app.variables };
  for (const name of app.generate ?? []) out[name] = made();
  for (const q of app.ask ?? []) out[q.name] = answers[q.name] ?? q.default ?? "";
  return out;
}

/**
 * Which of a new service's variables are sealed from the start: the secrets made for it, and any
 * whose name reads as a secret (as New variable pre-checks it). A reference stays as it is: it
 * reads as sealed when what it reads is.
 */
export function sealedFor(app: ProjectImport["apps"][string], variables: Record<string, string>): string[] {
  const made = new Set(app.generate ?? []);
  return Object.entries(variables)
    .filter(([k, v]) => made.has(k) || (looksSecret(k) && !v.includes("${{")))
    .map(([k]) => k);
}

/** A file, read by rolld, and what applying it to the project would do. */
export type ImportRead = { imp: ProjectImport; have: ImportHave; steps: ImportStep[] };

/** The same without one of its apps, and what only that one used, or without one of its databases. An app that's here already is still what the others link to. */
export function without({ imp, have }: ImportRead, name: string): ImportRead {
  const uses = new Set(imp.apps[name]?.links.filter((l) => l.kind !== "service").map((l) => l.name));
  let apps = Object.entries(imp.apps).filter(([n]) => n !== name);
  const gone = (db: string) => (name in imp.apps ? uses.has(db) && !apps.some(([, a]) => a.links.some((l) => l.kind !== "service" && l.name === db)) : db === name);
  const databases = Object.fromEntries(Object.entries(imp.databases).filter(([n]) => !gone(n)));
  apps = apps.map(([n, a]) => [n, { ...a, links: a.links.filter((l) => (l.kind === "service" ? l.name !== name || have.services.has(name) : l.name in databases)) }]);
  const rest = { ...imp, apps: Object.fromEntries(apps), databases };
  return { imp: rest, have, steps: planImport(rest, have) };
}

/** Reads it and plans it against what the project has. Nothing is made. */
export async function readImport(project: WorkspaceProject, from: Parameters<typeof appsApi.importProject>[0]): Promise<ImportRead> {
  const imp = await appsApi.importProject(from);
  const services = new Map<string, { service: Service; links: Link[] }>();
  for (const s of await appsApi.services(project.id)) services.set(s.name, { service: s, links: await appsApi.links(s.id) });
  // Its databases are the ones on its canvas (another project's `db` is never this one's),
  // named by their products: a listing that fails stops here rather than reading as none,
  // which would make a second `db`.
  const kinds = new Set(Object.values(imp.databases).map((d) => d.kind));
  const names = new Map<string, string>();
  if (kinds.has("postgres")) for (const p of await api.projects()) names.set(`postgres:${p.id}`, p.name);
  if (kinds.has("redis")) for (const d of await redisApi.list()) names.set(`redis:${d.id}`, d.name);
  if (kinds.has("bucket")) for (const b of await storageApi.buckets()) names.set(`bucket:${b.name}`, b.name);
  if (kinds.has("stream")) for (const s of await streams.list()) names.set(`stream:${s.id}`, s.name);
  if (kinds.has("nosql")) for (const d of await nosqlApi.list()) names.set(`nosql:${d.id}`, d.name);
  if (kinds.has("search")) for (const c of await searchApi.list()) names.set(`search:${c.id}`, c.name);
  const dbs = new Map<string, string>();
  for (const r of project.resources) {
    const n = names.get(`${r.kind}:${r.ref}`);
    if (n) dbs.set(dbKey(r.kind, n), r.ref);
  }
  // Who may let an app add and delete files is asked only where the file brings a bucket.
  const known = kinds.has("bucket") && accessKnown(services.size ? [...services.values()].map((s) => s.service) : await appsApi.regions().catch(() => []));
  const can = known ? await workspaceApi.can(project.id).catch(() => null) : null;
  const gives = can ? canDo(can, "project", undefined, "admin") === "yes" : manages(project.role);
  const have: ImportHave = { services, dbs, ...(known && { newBucket: gives ? "write" : "read" }) };
  return { imp, have, steps: planImport(imp, have) };
}

/** Makes what's missing, the first new service at `spot`. `answers`: what the file asks, by service and name. What was made stays when a step fails, and is in `made`: importing again only does what's left. */
export async function applyImport({ project, read: { imp, have }, spot, answers, step, made }: { project: WorkspaceProject; read: ImportRead; spot: { x: number; y: number }; answers: Record<string, Record<string, string>>; step: (now: string) => void; made: Service[] }): Promise<void> {
  const taken: { x: number; y: number }[] = [...project.resources, spot];
  const beside = () => {
    const at = spotNear(taken, spot);
    taken.push(at);
    return at;
  };
  const dbs = new Map(have.dbs);
  for (const [name, d] of Object.entries(imp.databases)) {
    if (dbs.has(dbKey(d.kind, name))) continue;
    step(`Making the ${dbLabel(d.kind)} ${name}…`);
    const at = beside();
    const ref = await workspace.make(project.id, d.kind, name, at).catch((e: unknown) => {
      if (!(e instanceof PlaceError)) throw e;
      workspace.unplaced(project.id, d.kind, name, at, e);
      return e.ref;
    });
    dbs.set(dbKey(d.kind, name), ref);
  }
  // Links to other apps wait until every app is made (one may name an app made after it).
  const ids = new Map([...have.services].map(([n, s]) => [n, s.service.id]));
  const later: { id: string; target: string; there?: Link[] }[] = [];
  for (const [name, a] of inReleaseOrder(imp.apps)) {
    const uses = a.links.filter((l) => l.kind !== "service").map((l) => ({ ...l, ref: dbs.get(dbKey(l.kind, l.name))! }));
    const links = uses.map((l) => ({ kind: l.kind, ref: l.ref, access: accessOf(imp, have, l) }));
    const there = have.services.get(name);
    const toApps = a.links.filter((l) => l.kind === "service").map((l) => l.name);
    if (!there) {
      step(`Making ${name}…`);
      const at = made.length ? beside() : spot;
      const root = "root" in a.source && a.source.root ? { root: a.source.root } : {};
      const source: Source =
        a.source.kind === "repo"
          ? { kind: "repo", repo: a.source.repo, ...root }
          : a.source.kind === "git"
            ? { kind: "git", url: a.source.url, ...root }
            : a.source.kind === "image"
              ? { kind: "image", image: a.source.image }
              : { kind: "upload" };
      const variables = variablesFor(a, answers[name] ?? {});
      const sealed = sealedFor(a, variables);
      const s = await appsApi.create({ project: project.id, name, source, ...(a.template ? { template: a.template } : {}), ...(Object.keys(a.run).length ? { run: a.run } : {}), ...(a.build && Object.keys(a.build).length ? { build: a.build } : {}), ...(Object.keys(variables).length ? { variables } : {}), ...(sealed.length ? { sealed } : {}), ...(links.length ? { links } : {}), ...(a.branch ? { branch: a.branch } : {}), ...at });
      workspace.added(project.id, serviceView(s), at.x, at.y);
      made.push(s);
      ids.set(name, s.id);
      for (const t of toApps) later.push({ id: s.id, target: t });
      await applyEnvironments(s.id, a.environments, new Set(), step);
      continue;
    }
    await applyEnvironments(there.service.id, a.environments, new Set(there.service.environments.map((e) => e.name)), step);
    for (const t of toApps) later.push({ id: there.service.id, target: t, there: there.links });
    const id = there.service.id;
    const run = there.service.run as unknown as Record<string, unknown>;
    const differs = Object.fromEntries(Object.entries(a.run).filter(([k, v]) => !same(run[k], v)));
    if (Object.keys(differs).length) {
      step(`Setting ${name}…`);
      await appsApi.update(id, { run: differs });
    }
    for (const l of uses) {
      const has = there.links.find((x) => x.kind === l.kind && x.ref === l.ref);
      // One that's connected keeps what it may do, unless the file says it.
      const access = has ? imp.databases[l.name]?.access : accessOf(imp, have, l);
      if (!has || (access && has.access && has.access !== access)) await appsApi.link(id, l.kind, l.ref, has?.prefix, undefined, access);
    }
    if (a.source.kind === "image" && there.service.source.kind === "image" && there.service.source.image !== a.source.image) {
      // Deployed first, then made the service's image: a deploy that's refused leaves the
      // service as it was, so reading the file again still shows the deploy to do.
      step(`Deploying ${name}…`);
      await appsApi.deploy(id, "production", { image: a.source.image });
      await appsApi.update(id, { source: { kind: "image", image: a.source.image } });
    }
  }
  for (const l of later) {
    const ref = ids.get(l.target);
    if (!ref || l.there?.some((x) => x.kind === "service" && x.ref === ref)) continue;
    step(`Linking to ${l.target}…`);
    await appsApi.link(l.id, "service", ref);
  }
}
