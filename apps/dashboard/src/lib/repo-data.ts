/**
 * Where a public page's data comes from. The server reads anonymously (`code-server.ts`,
 * `repo-server.ts`), so every page renders for everyone, crawlers included. A signed-in viewer's
 * browser asks again with their session (the cookie only the API's host gets) or saved token: a
 * repo they can read but the world can't is found that way, and its pages read through the same
 * readers (`repo-read.ts`) in the browser. Loaders `await import()` this module.
 */

import type { CommitFilter } from "./commit-filter";
import { ApiError, createCodeApi, isNotFound, type CodeApi, type Owner, type Repo, type RunFilter } from "./code-api";
import type { RepoLookup } from "./code-server";
import { getToken } from "./code-token";
import { ROLL_API } from "./roll-api";
import { createReleasesApi, type ReleasesApi } from "./releases-api";
import * as read from "./repo-read";
import { hintIn } from "./signed-in-hint";
import { namesViewer } from "./names-viewer";

/** Whether this browser reads as someone (a session, or a saved token). Never on the server. */
export function asSomeone(): boolean {
  return typeof document !== "undefined" && (hintIn(document.cookie) || Boolean(getToken()));
}

let browser: CodeApi | null = null;
/** roll code from the browser, as the viewer; quiet: a 401 here never opens a sign-in prompt. */
export const viewerCode = () => (browser ??= createCodeApi(ROLL_API, getToken));
let browserReleases: ReleasesApi | undefined;
const viewerReleases = () => (browserReleases ??= createReleasesApi(ROLL_API, getToken));

/** Whether a repo's pages read in the browser: only a repo the world can't read. */
const inBrowser = (repo: Repo) => repo.visibility !== "public" && typeof document !== "undefined";

/**
 * A repo by owner and name, as this viewer sees it: anonymously on the server (only public repos),
 * and with the viewer's session in a signed-in browser, so a private repo they can read is there
 * and stays a 404 for everyone else.
 */
export async function findRepo(owner: string, name: string): Promise<RepoLookup> {
  if (asSomeone()) {
    try {
      const repo = await viewerCode().repo(`${owner}/${name}`);
      // The API answers a renamed repo by following it: the name it ends on is where it lives now.
      if (repo.full_name.toLowerCase() !== `${owner}/${name}`.toLowerCase()) return { redirect: repo.full_name };
      return { repo };
    } catch (e) {
      if (isNotFound(e)) return null;
      // A token that stopped working reads as nobody: ask as the world does.
      if (!(e instanceof ApiError && e.status === 401)) throw e;
    }
  }
  const { lookupRepo } = await import("./code-server");
  return lookupRepo({ data: { owner, repo: name } });
}

/** An owner, the repos this viewer can see of theirs and their latest landings; the server's anonymous answer otherwise. */
export async function findOwner(name: string): Promise<read.OwnerPage> {
  if (asSomeone()) {
    try {
      return await read.readOwner(viewerCode(), name);
    } catch (e) {
      if (!(e instanceof ApiError && e.status === 401)) throw e;
    }
  }
  const { loadOwner } = await import("./code-server");
  return loadOwner({ data: name });
}

export async function home(repo: Repo, rev: string) {
  if (inBrowser(repo)) return read.readHome(viewerCode(), viewerReleases(), repo.full_name, rev);
  const { loadHome } = await import("./repo-server");
  return loadHome({ data: { repo: repo.full_name, rev } });
}

/** The same as whoever is looking, for its page in a project (components/resource/repo). */
export const viewerHome = (repo: Repo) => read.readHome(viewerCode(), viewerReleases(), repo.full_name, repo.default_branch);

export async function directory(repo: Repo, rev: string, path: string) {
  if (inBrowser(repo)) return read.readDirectory(viewerCode(), repo.full_name, rev, path);
  const { loadDirectory } = await import("./code-server");
  return loadDirectory({ data: { repo: repo.full_name, rev, path } });
}

export async function blob(repo: Repo, rev: string, path: string, plain: boolean) {
  if (inBrowser(repo)) return read.readBlob(viewerCode(), repo.full_name, rev, path, plain);
  const { loadBlob } = await import("./repo-server");
  return loadBlob({ data: { repo: repo.full_name, rev, path, plain } });
}

export async function commits(repo: Repo, rev: string, path?: string, cursor?: string, filter: CommitFilter = {}) {
  if (inBrowser(repo)) return read.readCommits(viewerCode(), repo.full_name, rev, path, cursor, filter);
  const { loadCommits } = await import("./repo-server");
  return loadCommits({ data: { repo: repo.full_name, rev, path, cursor, filter } });
}

export async function revisionExists(repo: Repo, rev: string) {
  if (inBrowser(repo)) return read.readRevisionExists(viewerCode(), repo.full_name, rev);
  const { loadRevisionExists } = await import("./repo-server");
  return loadRevisionExists({ data: { repo: repo.full_name, rev } });
}

export async function refsWithin(repo: Repo, path: string) {
  if (inBrowser(repo)) return read.readRefsWithin(viewerCode(), repo.full_name, path);
  const { loadRefsWithin } = await import("./repo-server");
  return loadRefsWithin({ data: { repo: repo.full_name, path } });
}

// A release's drafts are its writers': read as the viewer whenever the browser is someone's.
export async function releases(repo: Repo, before?: string) {
  if (inBrowser(repo) || asSomeone()) return read.readReleases(viewerReleases(), repo.full_name, before);
  const { loadReleases } = await import("./repo-server");
  return loadReleases({ data: { repo: repo.full_name, before } });
}

export async function latestRelease(repo: Repo) {
  if (inBrowser(repo) || asSomeone()) return read.readLatestRelease(viewerReleases(), repo.full_name);
  const { loadLatestRelease } = await import("./repo-server");
  return loadLatestRelease({ data: { repo: repo.full_name } });
}

export async function release(repo: Repo, tag: string) {
  if (inBrowser(repo) || asSomeone()) return read.readRelease(viewerReleases(), repo.full_name, tag);
  const { loadRelease } = await import("./repo-server");
  return loadRelease({ data: { repo: repo.full_name, tag } });
}

export async function branches(repo: Repo) {
  if (inBrowser(repo)) return read.readBranches(viewerCode(), viewerReleases(), repo.full_name);
  const { loadBranches } = await import("./repo-server");
  return loadBranches({ data: { repo: repo.full_name } });
}

export async function compare(repo: Repo, base: string, head: string) {
  if (inBrowser(repo)) return read.readCompare(viewerCode(), repo.full_name, base, head);
  const { loadCompare } = await import("./repo-server");
  return loadCompare({ data: { repo: repo.full_name, base, head } });
}

export async function changeset(repo: Repo, id: string) {
  if (inBrowser(repo)) return read.readChangeset(viewerCode(), repo.full_name, id);
  const { loadChangeset } = await import("./repo-server");
  return loadChangeset({ data: { repo: repo.full_name, id } });
}

/** A changeset's and a compare's files again, whole: what a large one's page left for later
 *  (`lib/diff-later.ts`), read as whoever is looking. */
export const changesetFiles = (repo: string, id: string) => filesOf((code) => code.changeset(repo, id));
export const compareFiles = (repo: string, base: string, head: string) => filesOf((code) => code.compare(repo, base, head));
async function filesOf<T>(ask: (code: CodeApi) => Promise<{ files: T }>): Promise<T> {
  try {
    return (await ask(viewerCode())).files;
  } catch (e) {
    // A token that stopped working reads as nobody, as it did for the page (`findRepo`).
    if (!(e instanceof ApiError && e.status === 401)) throw e;
    return (await ask(createCodeApi(ROLL_API))).files;
  }
}

export async function changes(repo: Repo, tab: read.ChangeTab, page: { before?: number; page?: number; q?: string } = {}) {
  // `@me` is the viewer: only their own session can say who that is (the route loads it here).
  // Signed out, it's nobody: nothing matches (never an error page).
  if (namesViewer(page.q) && !asSomeone()) return { changes: [], capped: false, now: read.nowSeconds() };
  if (inBrowser(repo) || namesViewer(page.q)) return read.readChanges(viewerCode(), repo.full_name, tab, page);
  const { loadChanges } = await import("./repo-server");
  return loadChanges({ data: { repo: repo.full_name, tab, ...page } });
}

export async function change(repo: Repo, number: string) {
  if (inBrowser(repo)) return read.readChange(viewerCode(), repo.full_name, number);
  const { loadChange } = await import("./repo-server");
  return loadChange({ data: { repo: repo.full_name, number } });
}

export async function runs(repo: Repo, filter: RunFilter) {
  if (inBrowser(repo)) return read.readRuns(viewerCode(), repo.full_name, filter);
  const { loadRuns } = await import("./repo-server");
  return loadRuns({ data: { repo: repo.full_name, filter } });
}

export async function run(repo: Repo, number: string) {
  if (inBrowser(repo)) return read.readRun(viewerCode(), repo.full_name, number);
  const { loadRun } = await import("./repo-server");
  return loadRun({ data: { repo: repo.full_name, number } });
}

export async function work(repo: Repo, tab: read.WorkTab = "active", page: { before?: number; page?: number; q?: string } = {}) {
  if (namesViewer(page.q) && !asSomeone()) return { items: [], capped: false, now: read.nowSeconds() };
  if (inBrowser(repo) || namesViewer(page.q)) return read.readWork(viewerCode(), repo.full_name, tab, page);
  const { loadWork } = await import("./repo-server");
  return loadWork({ data: { repo: repo.full_name, tab, ...page } });
}

export async function workItem(repo: Repo, number: number) {
  // A private repo's comments are the conversation's own read, as the viewer.
  if (inBrowser(repo)) return { ...(await read.readWorkItem(viewerCode(), repo.full_name, number)), comments: null };
  const { loadWorkItem } = await import("./repo-server");
  return loadWorkItem({ data: { repo: repo.full_name, number } });
}

export async function search(repo: Repo, query: read.Query) {
  if (inBrowser(repo)) return read.runSearch(viewerCode(), repo.full_name, query);
  const { search: run } = await import("./repo-server");
  return run({ data: { repo: repo.full_name, query } });
}
