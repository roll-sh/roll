/**
 * The public repo pages' server functions (home, files, history, changes, work, search): the
 * readers in `repo-read.ts`, run anonymously against `ROLL_API_URL`. Loaders reach them through
 * `repo-data.ts`, which `await import()`s this module, so the server-function runtime loads with a
 * repo page instead of in every page's entry.
 */

import { readFilter, type CommitFilter } from "./commit-filter";
import { createServerFn } from "@tanstack/react-start";
import { createBotsApi } from "./bots-api";
import { serverCode } from "./code-server";
import { firstOf } from "./diff-later";
import { createReleasesApi } from "./releases-api";
import { serverApi } from "./roll-api";
import type { RunFilter } from "./code-api";
import { readBlob, readRevisionExists, readRefsWithin, readBranches, readChange, readChanges, readChangeset, readCompare, readCommits, readHome, readLatestRelease, readRelease, readReleases, readRun, readRuns, readWork, readWorkItem, runSearch, type ChangeTab, type Query, type WorkTab } from "./repo-read";

export const loadHome = createServerFn({ method: "GET" })
  .validator((d: { repo: string; rev: string }) => d)
  .handler(({ data: { repo, rev } }) => readHome(serverCode(), createReleasesApi(serverApi()), repo, rev));

/** One file, read and prepared on the server: the bytes never leave it, only what the page shows. */
export const loadBlob = createServerFn({ method: "GET" })
  .validator((d: { repo: string; rev: string; path: string; plain: boolean }) => d)
  .handler(({ data: { repo, rev, path, plain } }) => readBlob(serverCode(), repo, rev, path, plain));

export const loadCommits = createServerFn({ method: "GET" })
  .validator((d: { repo: string; rev: string; path?: string; cursor?: string; filter?: CommitFilter }) => ({ ...d, filter: readFilter(d.filter ?? {}) }))
  .handler(({ data: { repo, rev, path, cursor, filter } }) => readCommits(serverCode(), repo, rev, path, cursor, filter));

export const loadRevisionExists = createServerFn({ method: "GET" })
  .validator((d: { repo: string; rev: string }) => d)
  .handler(({ data: { repo, rev } }) => readRevisionExists(serverCode(), repo, rev));

export const loadRefsWithin = createServerFn({ method: "GET" })
  .validator((d: { repo: string; path: string }) => d)
  .handler(({ data: { repo, path } }) => readRefsWithin(serverCode(), repo, path));

export const loadReleases = createServerFn({ method: "GET" })
  .validator((d: { repo: string; before?: string }) => d)
  .handler(({ data: { repo, before } }) => readReleases(createReleasesApi(serverApi()), repo, before));

export const loadLatestRelease = createServerFn({ method: "GET" })
  .validator((d: { repo: string }) => d)
  .handler(({ data: { repo } }) => readLatestRelease(createReleasesApi(serverApi()), repo));

export const loadRelease = createServerFn({ method: "GET" })
  .validator((d: { repo: string; tag: string }) => d)
  .handler(({ data: { repo, tag } }) => readRelease(createReleasesApi(serverApi()), repo, tag));

export const loadBranches = createServerFn({ method: "GET" })
  .validator((d: { repo: string }) => d)
  .handler(({ data: { repo } }) => readBranches(serverCode(), createReleasesApi(serverApi()), repo));

export const loadCompare = createServerFn({ method: "GET" })
  .validator((d: { repo: string; base: string; head: string }) => d)
  .handler(async ({ data: { repo, base, head } }) => {
    const read = await readCompare(serverCode(), repo, base, head);
    return { ...read, cmp: firstOf(read.cmp) };
  });

export const loadChangeset = createServerFn({ method: "GET" })
  .validator((d: { repo: string; id: string }) => d)
  .handler(async ({ data: { repo, id } }) => {
    const read = await readChangeset(serverCode(), repo, id);
    return { ...read, cs: firstOf(read.cs) };
  });

export const loadChanges = createServerFn({ method: "GET" })
  .validator((d: { repo: string; tab: ChangeTab; before?: number; page?: number; q?: string }) => d)
  .handler(({ data: { repo, tab, before, page, q } }) => readChanges(serverCode(), repo, tab, { before, page, q }));

export const loadChange = createServerFn({ method: "GET" })
  .validator((d: { repo: string; number: string }) => d)
  .handler(async ({ data: { repo, number } }) => {
    const read = await readChange(serverCode(), repo, number);
    return read && { ...read, diff: firstOf(read.diff) };
  });

export const loadWork = createServerFn({ method: "GET" })
  .validator((d: { repo: string; tab: WorkTab; before?: number; page?: number; q?: string }) => d)
  .handler(({ data: { repo, tab, before, page, q } }) => readWork(serverCode(), repo, tab, { before, page, q }));

export const loadWorkItem = createServerFn({ method: "GET" })
  .validator((d: { repo: string; number: number }) => d)
  .handler(async ({ data }) => {
    const read = await readWorkItem(serverCode(), data.repo, data.number);
    // Its comments in the served page (GitHub's): a crawler and a slow phone read the conversation,
    // not a spinner. Anonymous like the rest; a failed read leaves them to the browser.
    const comments = read.item ? await createBotsApi(serverApi()).comments({ kind: "work", id: read.item.id }).catch(() => null) : null;
    return { ...read, comments };
  });

export const search = createServerFn({ method: "GET" })
  .validator((d: { repo: string; query: Query }) => d)
  .handler(({ data: { repo, query } }) => runSearch(serverCode(), repo, query));

export const loadRuns = createServerFn({ method: "GET" })
  .validator((d: { repo: string; filter: RunFilter }) => d)
  .handler(({ data: { repo, filter } }) => readRuns(serverCode(), repo, filter));

export const loadRun = createServerFn({ method: "GET" })
  .validator((d: { repo: string; number: string }) => d)
  .handler(({ data: { repo, number } }) => readRun(serverCode(), repo, number));
