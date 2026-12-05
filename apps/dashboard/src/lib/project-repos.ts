/**
 * A project's repositories: what a person picked for it (one already on roll, one on GitHub or
 * another host to connect, a plain git remote, a new one), and making the pick real: the repository in roll code, then its card on
 * the project's canvas. The New project dialog and the canvas's Repository sheet both go through
 * here, so they can't drift.
 */

import { codeApi, type GithubRepo, type HostConnection, type HostRepo, type Repo, type Visibility } from "./code-api";
import { nameFromPath } from "./hosts";
import { repo as repoView } from "./workspace-resources";
import { workspace } from "./workspace-store";

export type RepoPick =
  /** A repository roll code already has. */
  | { type: "existing"; repo: Repo }
  /** A GitHub repository roll's App can see: roll imports it and mirrors it from then on. */
  | { type: "github"; installation: number; repo: GithubRepo }
  /** A repository on another host, through one of `owner`'s connections to it (so it's made under `owner`). */
  | { type: "host"; owner: string; connection: Pick<HostConnection, "id" | "kind" | "base_url" | "workspace">; repo: HostRepo }
  /** Any git remote by its URL; the login (when it isn't public) is sealed to the repository roll makes. */
  | { type: "git"; url: string; username?: string; token?: string }
  /** A new, empty repository on roll. */
  | { type: "new"; name: string; visibility: Visibility };

export function pickKey(p: RepoPick): string {
  switch (p.type) {
    case "existing":
      return `roll:${p.repo.full_name}`;
    case "github":
      return `github:${p.repo.full_name}`;
    case "host":
      return `${p.connection.kind}:${p.connection.base_url}/${p.repo.path}`;
    case "git":
      return `git:${p.url}`;
    case "new":
      return `new:${p.name.toLowerCase()}`;
  }
}

/** Whether making it real needs an owner to make it under (anything roll code doesn't have yet). */
export const needsOwner = (p: RepoPick) => p.type === "new" || p.type === "git" || (p.type === "github" && !p.repo.connected_repo);

/** What roll calls the repository it makes for a pick, unless the person names it. */
export function pickName(p: RepoPick): string {
  switch (p.type) {
    case "existing":
      return p.repo.name;
    case "github":
      return p.repo.name;
    case "host":
      return nameFromPath(p.repo.path);
    case "git":
      return nameFromPath(p.url);
    case "new":
      return p.name;
  }
}

/** What changes about the repository roll makes for a pick (the sheet's own fields). */
export interface RepoOverrides {
  name?: string;
  visibility?: Visibility;
  default_branch?: string;
  description?: string;
}

/** The pick as a repository in roll code: found when roll has it, made otherwise (under `owner`). */
export async function realise(pick: RepoPick, owner: string, over: RepoOverrides = {}): Promise<Repo> {
  if (pick.type === "existing") return pick.repo;
  if (pick.type === "github") {
    const g = pick.repo;
    if (g.connected_repo) return codeApi.repo(g.connected_repo);
    return codeApi.createRepo({
      owner,
      name: over.name ?? g.name,
      description: over.description,
      default_branch: g.default_branch,
      visibility: over.visibility ?? (g.private ? "private" : "public"),
      source: { github: { installation_id: pick.installation, owner: g.owner, repo: g.name } },
    });
  }
  if (pick.type === "host") {
    const h = pick.repo;
    if (h.connected_repo) return codeApi.repo(h.connected_repo);
    // The host decides the default branch; the privacy too, unless the person chose.
    return codeApi.createRepo({
      owner: pick.owner,
      name: over.name ?? pickName(pick),
      description: over.description,
      visibility: over.visibility ?? (h.private ? "private" : "public"),
      source: { host: { connection: pick.connection.id, path: h.path } },
    });
  }
  if (pick.type === "git") {
    const login = { ...(pick.username?.trim() ? { username: pick.username.trim() } : {}), ...(pick.token ? { token: pick.token } : {}) };
    return codeApi.createRepo({
      owner,
      name: over.name ?? pickName(pick),
      description: over.description,
      visibility: over.visibility ?? "private",
      source: { git: { url: pick.url.trim(), ...login } },
    });
  }
  return codeApi.createRepo({
    owner,
    name: over.name ?? pick.name,
    description: over.description,
    default_branch: over.default_branch,
    visibility: over.visibility ?? pick.visibility,
    source: "native",
  });
}

/** Makes the pick real and puts its card on the project's canvas at `at`. */
export async function addRepo(projectId: string, pick: RepoPick, owner: string, at: { x: number; y: number }, over?: RepoOverrides): Promise<Repo> {
  const made = await realise(pick, owner, over);
  // The card needs its view before the canvas draws it (the inventory is only read now and then).
  workspace.refreshViews([repoView(made)]);
  await workspace.place(projectId, "repo", made.full_name, at.x, at.y);
  return made;
}
