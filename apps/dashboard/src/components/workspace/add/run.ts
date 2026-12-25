import { appsApi, refused, type NewService, type Plan, type Service } from "@/lib/apps-api";
import { makeFunction, STARTER } from "@/lib/apps-function";
import { bundleOf } from "@/lib/bundle";
import { codeApi, type Repo } from "@/lib/code-api";
import { filesSaid, LINKABLE, type FileAccess } from "@/lib/linkable";
import { looksSecret } from "@/lib/secret-names";
import { realise } from "@/lib/project-repos";
import type { ResourceKind, WorkspaceProject } from "@/lib/workspace-api";
import { KIND_LABEL, resourceKey, spotNear, suggestName } from "@/lib/workspace-resources";
import { PlaceError, refreshInventory, workspace, workspaceState, type Staged } from "@/lib/workspace-store";
import type { ImportRead } from "../../apps/import-run";
import { few } from "../settings/words";
import { trouble } from "../trouble";
import { lastOf, slug, unique, type Code, type Does } from "./items";

type Spot = { x: number; y: number };
/** What a file lets its apps do in a bucket, a sentence for each, and which of them loses its key by it while it runs. */
export function bucketsIn({ imp, steps, have }: ImportRead): string[] {
  const all = new Map<string, { apps: string[]; bucket: string; access: FileAccess; cut: boolean }>();
  for (const s of steps) {
    if (s.op !== "link" || !s.access) continue;
    const ref = have.dbs.get(`bucket:${s.db}`), app = have.services.get(s.service);
    // The plan says this one itself, with who could give more.
    if (!ref && have.newBucket === "read" && !imp.databases[s.db]?.access) continue;
    const cut = s.access === "read" && !!app?.links.some((l) => l.kind === "bucket" && l.ref === ref && l.access === "write") && app.service.environments.some((e) => e.active && !e.ephemeral);
    const key = [s.db, s.access, cut && s.service].join("/");
    const said = all.get(key);
    if (said) said.apps.push(s.service);
    else all.set(key, { apps: [s.service], bucket: s.db, access: s.access, cut });
  }
  return [...all.values()].map(({ apps, bucket, access, cut }) => filesSaid(few(apps), bucket, access) + (cut ? " The running app loses the bucket until its next deploy." : ""));
}
/** What an app is joined to, as its product says it. */
export type Links = NonNullable<Service["links"]>;
/** What an app starts with: the stores it's joined to, those that are still being made, those made for it first, and its variables. */
export type With = { links: readonly { kind: ResourceKind; ref: string }[]; coming: readonly Staged[]; fresh: readonly ResourceKind[]; variables: Record<string, string>; /** Folders of it, an app each. */ folders: readonly string[]; plan?: Plan; /** What it may do with the files of a bucket it's joined to, where that's a choice. */ files?: FileAccess };

/** Makes it under a name that's free. A service that was deleted keeps its name for a while and is on no canvas, so that's only known when it's asked for: the next name then. */
async function firstFree<T>(name: string, names: Set<string>, make: (called: string) => Promise<T>): Promise<T> {
  for (let tries = 1; ; tries++) {
    const called = unique(name, names);
    names.add(called);
    try {
      return await make(called);
    } catch (e) {
      if (tries === 9 || !refused(e, "name_taken")) throw e;
    }
  }
}

/** A store somebody asked for a moment ago, once it stands. One that only waits to be made is made now. */
async function standing(project: string, { id, kind, name }: Staged) {
  for (let asked = false; ; ) {
    const { staged, projects, inventory } = workspaceState();
    const now = staged[project]?.find((s) => s.id === id);
    // Its name was somebody's by the time it was made.
    if (now) name = now.name;
    if (!now) {
      const made = projects.find((p) => p.id === project)?.resources.find((r) => r.kind === kind && inventory.get(resourceKey(r))?.name === name);
      if (made) return { kind, ref: made.ref };
      throw new Error(`${name} isn't here any more.`);
    }
    if (now.phase !== "creating") {
      if (asked || now.phase === "failed") {
        const why = now.error ? trouble(now.error, "") : undefined;
        throw new Error(`${name} couldn't be made. ${why?.says ?? ""}`.trim(), { cause: why?.exact });
      }
      void workspace.deploy(project, id);
      asked = true;
    }
    await new Promise((f) => setTimeout(f, 300));
  }
}

/**
 * An app from its code, in production: what it needs is made first, so its variables are there on its first
 * start. `landed` is told each app as soon as it's made; a folder is sent after that, in what this answers.
 */
export async function deploy(project: WorkspaceProject, code: Code, at: Spot, taken: (kind: ResourceKind) => Set<string>, { links, coming, fresh, variables, folders, plan, files }: With, step: (now: string) => void, landed: (s: Service, at: Spot, links: Links) => void): Promise<() => Promise<void>> {
  const joined = [...links];
  const names = new Set(taken("service"));
  const spots: Spot[] = [...project.resources, at];
  const beside = () => {
    const next = spotNear(spots, at);
    spots.push(next);
    return next;
  };
  for (const s of coming) {
    step(`Waiting for ${s.name}`);
    joined.push(await standing(project.id, s));
  }
  for (const kind of fresh) {
    step(`Making a ${KIND_LABEL[kind]}`);
    const [name, spot] = [suggestName(kind, project.name, taken(kind)), beside()];
    const ref = await workspace.make(project.id, kind, name, spot).catch((e: unknown) => {
      if (!(e instanceof PlaceError)) throw e;
      // It was made: a second one is nobody's wish.
      workspace.unplaced(project.id, kind, name, spot, e);
      return e.ref;
    });
    joined.push({ kind, ref });
  }
  if (fresh.length) void refreshInventory();
  const keys = Object.keys(variables);
  const told: Links = joined.map((l) => ({ kind: LINKABLE[l.kind]!, ref: l.ref, ...(l.kind === "bucket" && files && { access: files }) }));
  const common = {
    project: project.id,
    ...(told.length && { links: told }),
    ...(keys.length && { variables, sealed: keys.filter(looksSecret) }),
    ...(code.from === "git" && code.branch && { branch: code.branch }),
  } satisfies Partial<NewService>;
  const { pre_deploy, health_path } = plan?.suggest ?? {};
  const make = async (name: string, spot: Spot, own: Pick<NewService, "source"> & Partial<NewService>) => {
    const made = await firstFree(slug(name), names, (called) => {
      step(`Making ${called}`);
      return appsApi.create({ ...common, ...own, name: called, ...spot });
    });
    landed(made, spot, told);
    return made;
  };
  const run = pre_deploy || health_path ? { run: { ...(pre_deploy && { pre_deploy }), ...(health_path && { health_path }) } } : {};
  if (code.from === "folder") {
    const made = await make(code.name, at, { source: { kind: "upload" }, ...run });
    return async () => {
      const { body, files } = await bundleOf([...code.files]);
      await appsApi.uploadDeploy(made.id, "production", body, `${code.name}, from this computer (${files} ${files === 1 ? "file" : "files"})`);
    };
  }
  if (code.from === "image") await make(lastOf(code.image.replace(/(:[\w.-]+|@.*)$/, "")), at, { source: { kind: "image", image: code.image } });
  else {
    const source = code.from === "repo" ? { kind: "repo" as const, repo: code.repo } : { kind: "git" as const, url: code.url };
    // What the plan suggests is about the one folder it read.
    if (folders.length > 1) for (const [i, root] of folders.entries()) await make(lastOf(root), i ? beside() : at, { source: { ...source, root }, build: { watch: [`${root}/**`] } });
    else {
      const root = folders[0] ?? (code.from === "git" ? code.root : undefined);
      await make(lastOf(root || (code.from === "repo" ? code.repo : code.url)), at, { source: { ...source, ...(root && { root }) }, ...run });
    }
  }
  return async () => {};
}

/** One file that answers, to write the rest of. */
export const deployFunction = async (project: WorkspaceProject, at: Spot, taken: ReadonlySet<string>, links: Links) =>
  (await firstFree("function", new Set(taken), (name) => makeFunction(project.id, name, STARTER, at, undefined, links))).service;

/** Brings one of GitHub's to roll, and waits until its code is here. */
export async function bring({ installation, repo }: Extract<Does, { type: "bring" }>, owner: string, step: (now: string) => void): Promise<Repo> {
  let now = await realise({ type: "github", installation, repo }, owner);
  while (now.import?.state === "importing") {
    step(now.import.commits ? `${now.import.commits.toLocaleString("en")} commits` : "Importing");
    await new Promise((f) => setTimeout(f, 1200));
    now = await codeApi.repo(now.full_name);
  }
  if (now.import?.state === "error") throw new Error(`roll couldn't get ${repo.full_name}'s code from GitHub. Try again in a moment.`, { cause: now.import.error ?? undefined });
  return now;
}
