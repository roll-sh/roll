import { FileUp } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { appsApi, type ImportFile, type Link, type ProjectImport, type Run, type Service, type Source } from "@/lib/apps-api";
import { looksSecret } from "@/lib/secret-names";
import type { Template } from "@/lib/templates";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { redisApi } from "@/lib/redis-api";
import { nosqlApi } from "@/lib/nosql-api";
import { searchApi } from "@/lib/search-api";
import { api, streams } from "@/lib/roll-api";
import { storageApi } from "@/lib/storage-api";
import { freeSpot, service as serviceView } from "@/lib/workspace-resources";
import { PlaceError, refreshInventory, workspace } from "@/lib/workspace-store";
import { Label } from "../workspace/inspector";
import { Connecting } from "../loading";

type Db = ProjectImport["databases"][string]["kind"];

/** One line of what an import does, as `roll up --all` prints it: `+` made, `=` there, `~`
 *  changed, `↑` deployed, `!` stops it. */
export type ImportStep =
  | { op: "make-db"; kind: Db; name: string }
  | { op: "have-db"; kind: Db; name: string }
  | { op: "make-service"; name: string; from: string; upload: boolean }
  | { op: "have-service"; name: string; from: string }
  | { op: "link"; service: string; db: string }
  | { op: "settings"; service: string; keys: string[] }
  | { op: "deploy"; service: string }
  | { op: "environment"; service: string; env: string; make: boolean }
  | { op: "conflict"; service: string; text: string }
  | { op: "note"; service: string; text: string };

/** What's there: the project's services by name (with their links), its databases by kind and name. */
export interface ImportHave {
  services: Map<string, { service: Service; links: Link[] }>;
  dbs: Map<string, string>;
}

const dbKey = (kind: string, name: string) => `${kind}:${name}`;
/** `postgres database db`, `bucket uploads`, `stream events`. */
const dbLabel = (kind: string) => (kind === "bucket" || kind === "stream" ? kind : `${kind} database`);
const an = (kind: string) => `${kind === "image" || kind === "upload" ? "an" : "a"} ${kind}`;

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
      for (const l of a.links) out.push({ op: "link", service: name, db: l.name });
      for (const env of Object.keys(a.environments ?? {})) out.push({ op: "environment", service: name, env, make: true });
      continue;
    }
    // A link's target: a database by its name, or another app of the project.
    if (there.service.source.kind !== a.source.kind) {
      out.push({ op: "conflict", service: name, text: `${name} has ${an(there.service.source.kind)} source; the file makes it ${an(a.source.kind)} one: rename one of them` });
      continue;
    }
    out.push({ op: "have-service", name, from: fromLabel(there.service.source) });
    // A repo or root that differs isn't changed by an import (Settings changes it): said, not done.
    if (a.source.kind === "repo" && there.service.source.kind === "repo" && (a.source.repo !== there.service.source.repo || (a.source.root ?? "") !== (there.service.source.root ?? "")))
      out.push({ op: "note", service: name, text: `the file says ${from}; its source stays (Settings changes it)` });
    for (const l of a.links) {
      const ref = l.kind === "service" ? have.services.get(l.name)?.service.id : have.dbs.get(dbKey(l.kind, l.name));
      if (!ref || !there.links.some((x) => x.kind === l.kind && x.ref === ref)) out.push({ op: "link", service: name, db: l.name });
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
      return { mark: "~", text: `link ${s.service} to ${s.db}` };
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

const message = (e: unknown) => (e instanceof Error ? e.message : String(e));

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

/**
 * New service's "From a file": a project's roll.toml or a Compose file, read by rolld, planned
 * against what the project has (as `roll up --all` plans it), and applied with the usual calls:
 * databases made and placed first, so their variables are in the services' first deploys.
 */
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

/**
 * `repo`: its own roll.toml (a "deploy to roll" link), `git`: a public repository's by URL, or
 * `template`: a starter's; any of them read at
 * once, with no file to paste.
 */
export function ImportPane({ project, spot, onDone, repo, git, template }: { project: WorkspaceProject; spot: { x: number; y: number }; onDone: (made: Service[]) => void; repo?: string; git?: string; template?: Template }) {
  const [answers, setAnswers] = useState<Record<string, Record<string, string>>>({});
  const [text, setText] = useState("");
  const [filename, setFilename] = useState("");
  const [read, setRead] = useState<{ imp: ProjectImport; have: ImportHave; steps: ImportStep[] } | null>(null);
  const [busy, setBusy] = useState<"" | "reading" | "applying">("");
  const [step, setStep] = useState("");
  const [error, setError] = useState<string | null>(null);
  const picker = useRef<HTMLInputElement>(null);
  // Bumped on every change to the text: a read that answers after it is dropped.
  const gen = useRef(0);

  const look = async () => {
    const g = gen.current;
    setBusy("reading");
    setError(null);
    try {
      const imp = await appsApi.importProject(repo ? { repo } : git ? { git } : template ? { roll_toml: template.rollToml } : fileOf(text, filename));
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
      const have = { services, dbs };
      if (g === gen.current) setRead({ imp, have, steps: planImport(imp, have) });
    } catch (e) {
      if (g === gen.current) {
        setRead(null);
        setError(message(e));
      }
    } finally {
      setBusy("");
    }
  };

  const apply = async () => {
    if (!read) return;
    const { imp, have } = read;
    setBusy("applying");
    setError(null);
    const made: Service[] = [];
    try {
      const taken: { x: number; y: number }[] = [...project.resources, spot];
      const dbs = new Map(have.dbs);
      for (const [name, d] of Object.entries(imp.databases)) {
        if (dbs.has(dbKey(d.kind, name))) continue;
        setStep(`Making the ${dbLabel(d.kind)} ${name}…`);
        const at = freeSpot(taken);
        taken.push(at);
        const ref = await workspace.make(project.id, d.kind, name, at).catch((e: unknown) => {
          if (e instanceof PlaceError) return e.ref;
          throw e;
        });
        dbs.set(dbKey(d.kind, name), ref);
      }
      // Links to other apps wait until every app is made (one may name an app made after it).
      const ids = new Map([...have.services].map(([n, s]) => [n, s.service.id]));
      const later: { id: string; target: string; there?: Link[] }[] = [];
      for (const [name, a] of inReleaseOrder(imp.apps)) {
        const links = a.links.filter((l) => l.kind !== "service").map((l) => ({ kind: l.kind, ref: dbs.get(dbKey(l.kind, l.name))! }));
        const there = have.services.get(name);
        const toApps = a.links.filter((l) => l.kind === "service").map((l) => l.name);
        if (!there) {
          setStep(`Making ${name}…`);
          const at = taken.length === project.resources.length + 1 ? spot : freeSpot(taken);
          taken.push(at);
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
          await applyEnvironments(s.id, a.environments, new Set(), setStep);
          continue;
        }
        await applyEnvironments(there.service.id, a.environments, new Set(there.service.environments.map((e) => e.name)), setStep);
        for (const t of toApps) later.push({ id: there.service.id, target: t, there: there.links });
        const id = there.service.id;
        const run = there.service.run as unknown as Record<string, unknown>;
        const differs = Object.fromEntries(Object.entries(a.run).filter(([k, v]) => !same(run[k], v)));
        if (Object.keys(differs).length) {
          setStep(`Setting ${name}…`);
          await appsApi.update(id, { run: differs });
        }
        for (const l of links) if (!there.links.some((x) => x.kind === l.kind && x.ref === l.ref)) await appsApi.link(id, l.kind, l.ref);
        if (a.source.kind === "image" && there.service.source.kind === "image" && there.service.source.image !== a.source.image) {
          // Deployed first, then made the service's image: a deploy that's refused leaves the
          // service as it was, so reading the file again still shows the deploy to do.
          setStep(`Deploying ${name}…`);
          await appsApi.deploy(id, "production", { image: a.source.image });
          await appsApi.update(id, { source: { kind: "image", image: a.source.image } });
        }
      }
      for (const l of later) {
        const ref = ids.get(l.target);
        if (!ref || l.there?.some((x) => x.kind === "service" && x.ref === ref)) continue;
        setStep(`Linking to ${l.target}…`);
        await appsApi.link(l.id, "service", ref);
      }
      void refreshInventory();
      onDone(made);
    } catch (e) {
      // What's made stays; importing again does only what's left.
      setError(message(e));
      setRead(null);
      void refreshInventory();
    } finally {
      setBusy("");
      setStep("");
    }
  };

  // A repo's or a template's file is read at once: nothing to paste.
  const given = repo ?? git ?? template?.id;
  useEffect(() => {
    if (given) void look();
    // Once per repo or template.
  }, [given]); // eslint-disable-line react-hooks/exhaustive-deps
  // Questions for the services it makes (one already here keeps its variables).
  const asks = read ? Object.entries(read.imp.apps).filter(([n]) => !read.have.services.has(n)).flatMap(([n, a]) => (a.ask ?? []).map((q) => ({ app: n, ...q }))) : [];
  const madeSecrets = read ? Object.entries(read.imp.apps).filter(([n]) => !read.have.services.has(n)).flatMap(([n, a]) => (a.generate ?? []).map((g) => `${n}: ${g}`)) : [];
  const unanswered = asks.some((q) => !(answers[q.app]?.[q.name] ?? q.default ?? "").trim());
  const stops = read?.steps.some((s) => s.op === "conflict") ?? false;
  const todo = read?.steps.filter((s) => s.op !== "have-db" && s.op !== "have-service" && s.op !== "note").length ?? 0;

  return (
    <>
      {repo || git ? (
        <p className="text-[12px] text-muted">
          <span className="font-mono text-fg">{repo ?? git}</span>'s roll.toml, read by rolld; nothing is made until you apply.
        </p>
      ) : template ? (
        <details className="text-[12px] text-muted">
          <summary className="cursor-pointer select-none">The {template.name} template's roll.toml: nothing is made until you apply</summary>
          <pre className="mt-2 overflow-x-auto rounded-lg border border-line bg-canvas px-3 py-2 font-mono text-[11.5px] leading-relaxed text-fg">{template.rollToml}</pre>
        </details>
      ) : (
      <>
      <p className="mb-2 text-[12px] leading-relaxed text-pretty text-muted">Paste a roll.toml, a Compose file, or a render.yaml, fly.toml, railway.json or app.json. You see what it makes before anything is made.</p>
      <textarea
        value={text}
        onChange={(e) => {
          setText(e.target.value);
          // Typed or pasted over: what it is comes from the text now, not the file opened before.
          setFilename("");
          setRead(null);
          gen.current++;
        }}
        placeholder={'[apps.web]\nimage = "ghcr.io/acme/web:1"\nlinks = ["db"]\n[databases.db]\nkind = "postgres"'}
        spellCheck={false}
        rows={9}
        aria-label="roll.toml or Compose file"
        className="w-full resize-y rounded-lg border border-line-2 bg-canvas px-2.5 py-2 font-mono text-[12px] outline-none placeholder:text-subtle focus:border-accent/60"
      />
      <div className="mt-2 flex items-center gap-2">
        <input
          ref={picker}
          type="file"
          accept=".toml,.yaml,.yml"
          className="hidden"
          onChange={async (e) => {
            const f = e.target.files?.[0];
            if (!f) return;
            setFilename(f.name);
            setText(await f.text());
            setRead(null);
            gen.current++;
            e.target.value = "";
          }}
        />
        <button type="button" onClick={() => picker.current?.click()} className="inline-flex h-7 items-center gap-1.5 rounded-md border border-line-2 px-2 text-[12px] text-muted hover:text-fg">
          <FileUp className="size-3.5" /> Open a file
        </button>
        {filename && <span title={filename} className="truncate font-mono text-[11px] text-subtle">{filename}</span>}
        <button type="button" disabled={!text.trim() || busy !== ""} onClick={() => void look()} className="ml-auto inline-flex h-7 items-center rounded-md bg-fg/[0.07] px-2.5 text-[12px] text-fg hover:bg-fg/[0.1] disabled:opacity-50">
          {busy === "reading" ? <span className="shimmer">Reading…</span> : "Read it"}
        </button>
      </div>
      </>
      )}
      {given && busy === "reading" && <div className="mt-2 text-[12px] text-subtle"><Connecting shape="lines" rows={2} label="Reading it…" /></div>}
      {error && <p className="mt-2 text-[11.5px] text-danger">{error}</p>}
      {read && (
        <div className="rise mt-3">
          <Label>What it does</Label>
          <ul className="space-y-0.5 font-mono text-[11.5px]">
            {read.steps.map((s, i) => {
              const l = stepLine(s);
              return (
                <li key={i} className={`flex gap-2 ${s.op === "conflict" ? "text-danger" : l.mark === "=" ? "text-subtle" : "text-fg"}`}>
                  <span className={`w-3 shrink-0 ${l.mark === "+" || l.mark === "↑" ? "text-accent" : ""}`}>{l.mark}</span>
                  <span className="min-w-0 break-words">{l.text}</span>
                </li>
              );
            })}
          </ul>
          {read.imp.notes.length > 0 && (
            <ul className="mt-2 space-y-0.5 text-[11px] leading-relaxed text-muted">
              {read.imp.notes.map((n) => (
                <li key={n}>{n}</li>
              ))}
            </ul>
          )}
          {asks.length > 0 && (
            <div className="mt-3">
              <Label>It asks</Label>
              <div className="space-y-2">
                {asks.map((q) => (
                  <label key={`${q.app}.${q.name}`} className="block">
                    <span className="text-[11.5px] text-muted">
                      <span className="font-mono text-fg">{q.name}</span> for {q.app}: {q.ask}
                    </span>
                    <input
                      value={answers[q.app]?.[q.name] ?? q.default ?? ""}
                      onChange={(e) => setAnswers((all) => ({ ...all, [q.app]: { ...all[q.app], [q.name]: e.target.value } }))}
                      spellCheck={false}
                      autoComplete="off"
                      type={looksSecret(q.name) ? "password" : "text"}
                      aria-label={`${q.name} for ${q.app}`}
                      className="mt-1 h-8 w-full rounded-md border border-line-2 bg-canvas px-2 font-mono text-[12px] outline-none focus:border-accent/60"
                    />
                  </label>
                ))}
              </div>
            </div>
          )}
          {madeSecrets.length > 0 && <p className="mt-2 text-[11px] text-subtle">Made for you, once, never shown: {madeSecrets.join(", ")}</p>}
          {!given && !("roll_toml" in fileOf(text, filename)) && (
            <a
              href={`data:text/plain;charset=utf-8,${encodeURIComponent(read.imp.roll_toml)}`}
              download="roll.toml"
              className="mt-2 inline-block text-[11.5px] text-accent hover:underline"
            >
              Save it as roll.toml
            </a>
          )}
          <div className="mt-3 flex items-center gap-2">
            {step ? <span className="shimmer text-[11.5px] text-muted">{step}</span> : <span className="text-[11px] text-subtle">{stops ? "Rename the service in the file, or in roll, then read it again." : todo ? "Nothing is ever deleted: what the file leaves out stays." : "Everything in it is already here."}</span>}
            <button type="button" disabled={stops || !todo || unanswered || busy !== ""} onClick={() => void apply()} className="ml-auto inline-flex h-7 items-center rounded-md bg-fg px-2.5 text-[12px] font-medium text-bg disabled:opacity-50">
              {busy === "applying" ? "Applying…" : "Apply"}
            </button>
          </div>
        </div>
      )}
    </>
  );
}
