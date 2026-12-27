/**
 * What the canvas asks of roll besides the agents state and commands: sandboxes, renaming and
 * removing machines, the owner's roll code repos, starting a repo as a project, a thread's work
 * item, and the owner's documents (the canvas's arrangement, the agents settings).
 * `httpServices` talks to the relay and roll code; the demo answers the same interface in memory
 * (`agents-demo.ts`), and component tests pass fakes.
 */

import {
  agentsApi,
  CanvasConflict,
  MAX_CANVAS,
  MAX_SETTINGS,
  SettingsConflict,
  type AgentsApi,
  type EndpointProfile,
  type Machine,
  type MachineId,
  type MachineStyle,
  type InstallCode,
  type NewRepoProject,
  type Reply,
  type SavedCanvas,
  type SavedSettings,
  type TakeWork,
  type ThreadId,
  type WorkItemRef,
} from "./agents-api";
import type { GithubMe, GithubRepoChoice, GithubRepoList, Repo, RepoImport } from "./code-api";
import type { RepoPick } from "./project-repos";
import type { WorkspaceIcon } from "./workspace-api";
import { ApiError } from "./code-call";
import { codeShell } from "./code-shell";
import { checkEndpoint, ENDPOINT_LIMITS } from "./agents-endpoints";
import type { AutomationsApi } from "./automations-api";
import type { GatewayApi } from "./agents-gateway-api";
import type { PoolSummary } from "./agents-access";
import type { PoolJoin } from "./bots-api";
import type { RentStep } from "./pool-host";
import type { IntegrationsApi } from "./integrations-api";
import type { LinearApi } from "./linear-api";
import type { LookupApi } from "./lookup-api";
import { sandboxesApi, type Sandbox, type SandboxesApi } from "./sandboxes-api";

/** A repo to clone onto a machine (only what the picker shows). */
export type RepoChoice = Pick<Repo, "owner" | "name" | "full_name" | "description" | "visibility" | "updated_at">;

/** One of the person's roll projects (the workspace's, with its own page) that holds repos, as the add-project dialog lists it. */
export interface ProjectChoice {
  id: string;
  name: string;
  icon: WorkspaceIcon | null;
  /** The repos placed in it (`owner/name`), in the order they were added; the dialog keeps those the viewer reaches. */
  repos: string[];
}

/**
 * One owner's repos a machine can clone, as the add-project dialog groups them: the machine's
 * owner's own, then each org the viewer is in (every org, for the operator). A person's machine
 * works on any repo the person reaches, unless its org keeps its repos to its own machines
 * (docs/code/agents.md, "Agents in roll code").
 */
export interface RepoGroup {
  owner: string;
  org: boolean;
  /** Most recently updated first; empty when `closed`. */
  repos: RepoChoice[];
  /** Why its repos don't open on this owner's machines (the org's setting), said quietly in place of them. */
  closed?: string;
}

/**
 * A person's own GitHub, for picking a repo to work on (docs/code/http-api.md, "GitHub"): the
 * repositories their authorization of roll's GitHub App reaches, imported as a roll code repo of
 * the owner's before they're cloned.
 */
export interface GithubServices {
  me(owner: string): Promise<GithubMe>;
  /** GitHub's page to authorize roll on; it comes back to `returnTo` (a dashboard path). */
  connect(owner: string, returnTo: string): Promise<{ url: string }>;
  disconnect(owner: string): Promise<void>;
  repos(owner: string, q?: string): Promise<GithubRepoList>;
  /**
   * Imports `r` as the owner's roll code repo of the same name, answering once its history is in
   * (the import goes on in the background after the create: `progress` hears it).
   */
  import(owner: string, r: GithubRepoChoice, progress?: (p: RepoImport) => void): Promise<RepoChoice>;
}

/**
 * A document roll keeps per owner, opaque here: `load` is `null` before the first save; `save`
 * with `revision` saves only over that revision (0: none yet) and otherwise throws a conflict
 * holding what is there now (`CanvasConflict`, `SettingsConflict`); without it the last writer wins.
 */
export interface OwnerDoc {
  load(owner: string): Promise<{ doc: unknown; revision: number } | null>;
  save(owner: string, doc: unknown, revision?: number): Promise<{ revision: number }>;
}

export interface AgentsServices {
  sandboxes: Pick<SandboxesApi, "list" | "create" | "start" | "stop" | "update" | "disk" | "sharePort" | "remove" | "usage">;
  /** Renaming, colouring and removing (revoking) a machine: the owner's, from its settings. */
  machines: {
    rename(owner: string, machine: MachineId, name: string): Promise<Machine>;
    /** Its colour and kind, kept by the relay with its name (`null` clears one). */
    style(owner: string, machine: MachineId, style: MachineStyle): Promise<Machine>;
    remove(owner: string, machine: MachineId): Promise<void>;
    /** "Connect your computer": a one-use code for its command, and the machine it becomes. */
    installCode(owner: string): Promise<InstallCode>;
  };
  /** The owner's roll code repos, most recently updated first. */
  repos(owner: string): Promise<RepoChoice[]>;
  /** The repos `owner`'s machines can clone, by owner: theirs, then the viewer's orgs'. Unset: `repos` alone. */
  repoGroups?(owner: string): Promise<RepoGroup[]>;
  /** The roll projects holding repos; unset where there are none to read. */
  projects?(owner: string): Promise<ProjectChoice[]>;
  /** The person's GitHub repos; unset where there's no GitHub (the demo). */
  github?: GithubServices;
  /**
   * A repository picked from another host (GitLab, Bitbucket, Gitea, Forgejo, Azure DevOps, any git
   * remote: the dashboard's `ConnectFlow`) made the owner's roll code repo, answering once its
   * history is in; unset where there are no hosts (the demo).
   */
  hosts?: { make(owner: string, pick: RepoPick, progress?: (p: RepoImport) => void): Promise<RepoChoice> };
  /** Create a roll code repo and clone it onto the machine as a project. */
  createProject(owner: string, machine: MachineId, req: NewRepoProject): Promise<Reply>;
  /** The thread takes a work item; `null` when there's none to claim. */
  takeWork(owner: string, thread: ThreadId, req: TakeWork): Promise<WorkItemRef | null>;
  releaseWork(owner: string, thread: ThreadId): Promise<void>;
  /**
   * The canvas as the owner arranged it, kept by roll so every device shows the same (the canvas
   * parses it). Other devices hear a save as `AgentsData.canvas`.
   */
  canvas: OwnerDoc;
  /** The owner's agents settings (`owner-settings.ts` parses them). Other devices hear a save as `AgentsData.settings`. */
  settings: OwnerDoc;
  /** The owner's automations (`automations-api.ts`); unset: the Automations view says they aren't here. */
  automations?: AutomationsApi;
  /** The owner's Slack, Discord and GitHub connections (chat ops; `integrations-api.ts`). */
  integrations: IntegrationsApi;
  /** The owner's Linear workspace (`linear-api.ts`). */
  linear: LinearApi;
  /** The owner's endpoint profiles, kept by roll without a key (docs/code/agents.md, "Endpoints"). */
  endpoints: EndpointProfiles;
  /** The owner's model gateway plan (docs/code/gateway.md); unset: the Gateway section says it isn't here. */
  gateway?: GatewayApi;
  /** The org's CLIProxyAPI pool on the canvas (docs/code/bots.md §6.3). Unset: the canvas shows no pool card. */
  pool?: PoolService;
  /** The rows pickers show for an integration's things (`lookup-api.ts`): the server looks them up with the owner's token. */
  lookup: LookupApi;
}

/**
 * The org's pool as the canvas uses it. `get` is `null` when the owner has none or the caller can't
 * see it. Joining and leaving are an admin's (the pool's `…/machines`); the host seals each machine's
 * key to it, so nothing here carries one.
 */
export interface PoolService {
  get(owner: string): Promise<PoolSummary | null>;
  join?(owner: string, join: PoolJoin): Promise<void>;
  leave?(owner: string, machine: MachineId): Promise<void>;
  /** "+ Add → CLIProxyAPI on a sandbox": a pool is an org's, so it asks what the owner is first. */
  ownerKind?(owner: string): Promise<"org" | "person">;
  /** Rents the smallest sandbox and makes the pool on it (`lib/pool-host.ts`), saying each step. */
  /** `again`: the sandbox an earlier try rented, waited for instead of renting another. */
  onNewSandbox?(owner: string, onStep: (s: RentStep) => void, cancelled: () => boolean, again?: Sandbox): Promise<void>;
}

/** An owner's endpoint profiles: oldest first; `save` replaces by id, and its `sandbox_default` takes it off the others. */
export interface EndpointProfiles {
  list(owner: string): Promise<EndpointProfile[]>;
  save(owner: string, profile: Omit<EndpointProfile, "updated_at">): Promise<EndpointProfile>;
  remove(owner: string, id: string): Promise<void>;
}

/**
 * Profiles in memory (the demo, tests), with the relay's rules: the spec checked as the daemon
 * checks it, nothing but the spec and `sandbox_default` kept (a key sent along is dropped), one
 * sandbox default, at most 32.
 */
export function memoryEndpoints(seed: EndpointProfile[] = []): EndpointProfiles {
  const saved = new Map<string, EndpointProfile[]>();
  const of = (owner: string) => saved.get(owner) ?? (saved.set(owner, seed.map((p) => ({ ...p }))), saved.get(owner)!);
  return {
    list: async (owner) => of(owner).map((p) => ({ ...p })),
    save: async (owner, profile) => {
      const checked = checkEndpoint(profile);
      if ("error" in checked) throw new ApiError(checked.error, 422, null);
      const list = of(owner);
      const at = list.findIndex((p) => p.id === checked.spec.id);
      if (at < 0 && list.length >= ENDPOINT_LIMITS.endpoints) throw new ApiError(`an owner keeps at most ${ENDPOINT_LIMITS.endpoints} endpoints`, 422, null);
      const next: EndpointProfile = { ...checked.spec, ...(profile.sandbox_default ? { sandbox_default: true } : {}), updated_at: Date.now() };
      if (next.sandbox_default) for (const p of list) delete p.sandbox_default;
      if (at >= 0) list.splice(at, 1);
      list.push(next);
      return { ...next };
    },
    remove: async (owner, id) => {
      const list = of(owner);
      const at = list.findIndex((p) => p.id === id);
      if (at < 0) throw new ApiError(`endpoint ${id}`, 404, null);
      list.splice(at, 1);
    },
  };
}

const isObject = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);

/** `canvas` over the relay. */
export function httpCanvas(api: AgentsApi = agentsApi): OwnerDoc {
  return {
    load: async (owner) => {
      const c = await api.canvas(owner);
      return c.canvas === null ? null : { doc: c.canvas, revision: c.revision };
    },
    save: async (owner, doc, revision) => {
      if (!isObject(doc)) throw new TypeError("the canvas must be a JSON object");
      return { revision: (await api.saveCanvas(owner, doc, revision)).revision };
    },
  };
}

/** `settings` over the relay. */
export function httpSettings(api: AgentsApi = agentsApi): OwnerDoc {
  return {
    load: async (owner) => {
      const c = await api.settings(owner);
      return c.settings === null ? null : { doc: c.settings, revision: c.revision };
    },
    save: async (owner, doc, revision) => {
      if (!isObject(doc)) throw new TypeError("the settings must be a JSON object");
      return { revision: (await api.saveSettings(owner, doc, revision)).revision };
    },
  };
}

/**
 * An owner's document in memory, for the demo and tests: what the relay does with it (revisions,
 * conflicts, a size limit, a copy kept rather than the caller's object), without the network.
 */
function memoryDoc(what: string, max: number, conflict: (s: { doc: Record<string, unknown> | null; revision: number; updated_at: number | null }) => Error): OwnerDoc {
  const saved = new Map<string, { doc: string; revision: number; updated_at: number }>();
  return {
    load: async (owner) => {
      const s = saved.get(owner);
      return s ? { doc: JSON.parse(s.doc) as unknown, revision: s.revision } : null;
    },
    save: async (owner, doc, revision) => {
      if (!isObject(doc)) throw new TypeError(`the ${what} must be a JSON object`);
      const json = JSON.stringify(doc);
      if (new TextEncoder().encode(json).length > max) throw new ApiError(`the ${what} can be at most ${max} bytes of JSON`, 413, null);
      const s = saved.get(owner);
      const current = s?.revision ?? 0;
      if (revision !== undefined && revision !== current) {
        throw conflict(s ? { doc: JSON.parse(s.doc) as Record<string, unknown>, revision: s.revision, updated_at: s.updated_at } : { doc: null, revision: 0, updated_at: null });
      }
      saved.set(owner, { doc: json, revision: current + 1, updated_at: Date.now() });
      return { revision: current + 1 };
    },
  };
}

/** `canvas` in memory (the demo, tests). */
export function memoryCanvas(): OwnerDoc {
  return memoryDoc("canvas", MAX_CANVAS, (s) => new CanvasConflict({ canvas: s.doc, revision: s.revision, updated_at: s.updated_at } satisfies SavedCanvas));
}

/** `settings` in memory (the demo, tests). */
export function memorySettings(): OwnerDoc {
  return memoryDoc("settings", MAX_SETTINGS, (s) => new SettingsConflict({ settings: s.doc, revision: s.revision, updated_at: s.updated_at } satisfies SavedSettings));
}

/** How often an import from GitHub is checked on while it runs. */
const IMPORT_POLL_MS = 1000;

// GitHub is asked only when someone opens it, so the whole code client loads then, not with every page.
const code = () => import("./code-api").then((m) => m.codeApi);
// The same for the bots client (the pool).
const bots = () => import("./bots-api").then((m) => m.viewerBots);


/** `repo` once its history is in (a clone before that would be of an empty repo); `progress` hears the import. */
async function imported(repo: Repo, progress?: (p: RepoImport) => void): Promise<Repo> {
  const codeApi = await code();
  while (repo.import && repo.import.state === "importing") {
    progress?.(repo.import);
    await new Promise((done) => setTimeout(done, IMPORT_POLL_MS));
    repo = await codeApi.repo(repo.full_name);
  }
  if (repo.import?.state === "error") throw new Error(repo.import.error ?? `Importing ${repo.full_name} failed.`);
  return repo;
}

export function httpServices(
  api: AgentsApi = agentsApi,
  sandboxes: SandboxesApi = sandboxesApi,
  repos: (owner: string) => Promise<Repo[]> = (owner) => codeShell.repos(owner),
): AgentsServices {
  return {
    sandboxes,
    repos: async (owner) =>
      (await repos(owner))
        // The list is everything the caller can see; only the owner's own repos can be cloned.
        .filter((r) => r.owner === owner)
        .sort((a, b) => b.updated_at - a.updated_at),
    // Loaded with the add-project dialog's list, not with every page.
    repoGroups: (owner) => import("./agents-repo-groups").then((m) => m.repoGroups(owner, repos)),
    // Every project holding a repo: the dialog keeps the repos the viewer reaches (`repoGroups`).
    projects: async () => {
      const ws = await import("./workspace-store");
      if (ws.workspaceState().status !== "ready") await ws.loadWorkspace();
      return ws
        .workspaceState()
        .projects.map((p) => ({ id: p.id, name: p.name, icon: p.icon, repos: p.resources.filter((r) => r.kind === "repo").map((r) => r.ref) }))
        .filter((p) => p.repos.length > 0);
    },
    createProject: api.createProject,
    // The owner's one GitHub connection first (everyone in it imports through it); a person's own
    // authorization only where the owner has none (docs/code/http-api.md, "GitHub").
    github: {
      me: async (owner) => {
        const c = await code();
        const own = await c.ownerGithub(owner).catch(() => null);
        if (own && own.connections.length > 0) return { connected: true, enabled: true, login: own.connections.map((x) => x.account).join(", "), id: 0, avatar_url: null, expires_at: null };
        const me = await c.githubMe(owner).catch(() => null);
        if (me?.connected) return me;
        return { connected: false, enabled: !!own?.connect || !!me?.enabled };
      },
      connect: async (owner, returnTo) => {
        const c = await code();
        const own = await c.ownerGithub(owner).catch(() => null);
        return own?.can_manage && own.connect ? c.ownerGithubConnect(owner, returnTo) : c.githubAuthorize(owner, returnTo);
      },
      disconnect: async (owner) => (await code()).githubDisconnect(owner),
      repos: async (owner, q) => {
        const c = await code();
        const own = await c.ownerGithub(owner).catch(() => null);
        return own && own.connections.length > 0 ? c.ownerGithubRepos(owner, q) : c.githubRepos(owner, q);
      },
      import: async (owner, r, progress) => {
        const codeApi = await code();
        const repo = await codeApi.createRepo({
          owner,
          name: r.name,
          visibility: r.private ? "private" : "public",
          source: { github: { installation_id: r.installation_id, owner: r.owner, repo: r.name } },
        });
        return imported(repo, progress);
      },
    },
    hosts: {
      make: async (owner, pick, progress) => imported(await (await import("./project-repos")).realise(pick, owner), progress),
    },
    takeWork: api.takeWork,
    releaseWork: api.releaseWork,
    machines: { rename: api.renameMachine, style: api.styleMachine, remove: api.removeMachine, installCode: api.installCode },
    canvas: httpCanvas(api),
    settings: httpSettings(api),
    automations: api.automations,
    integrations: api.integrations,
    linear: api.linear,
    lookup: api.lookup,
    endpoints: { list: api.endpoints, save: api.saveEndpoint, remove: api.removeEndpoint },
    gateway: api.gateway,
    pool: {
      // An owner that isn't an org, or a caller who can't see its pool: no card, nothing said.
      get: async (owner) => (await bots()).pool(owner).catch(() => null),
      join: async (owner, j) => void (await (await bots()).joinPool(owner, j)),
      leave: async (owner, machine) => void (await (await bots()).leavePool(owner, machine)),
      ownerKind: async (owner) => ((await (await code()).owner(owner)).kind === "org" ? "org" : "person"),
      onNewSandbox: async (owner, onStep, cancelled, again) => {
        const [{ poolOnNewSandbox }, b] = await Promise.all([import("./pool-host"), bots()]);
        const deps = {
          list: () => sandboxes.list(owner),
          create: (req: Parameters<SandboxesApi["create"]>[1]) => sandboxes.create(owner, req),
          machines: () => api.machines(owner),
          createPool: (body: Parameters<typeof b.createPool>[1]) => b.createPool(owner, body),
          sleep: (ms: number) => new Promise<void>((r) => setTimeout(r, ms)),
          now: () => Date.now(),
        };
        await poolOnNewSandbox(deps, onStep, cancelled, again);
      },
    },
  };
}

/** `owner/repo#12`, `wi_…`: what the work field accepts. */
export function parseWorkRef(s: string): TakeWork | null {
  const t = s.trim();
  if (/^wi_[A-Za-z0-9]+$/.test(t)) return { work: t };
  if (/^[\w.-]+\/[\w.-]+#\d+$/.test(t)) return { work: t };
  if (/^[\w.-]+\/[\w.-]+$/.test(t)) return { repo: t };
  return null;
}
