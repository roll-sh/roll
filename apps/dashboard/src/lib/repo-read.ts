/**
 * What a repo page reads, as plain functions over a roll code client. The server functions
 * (`code-server.ts`, `repo-server.ts`) run them anonymously against `ROLL_API_URL`; a private repo's
 * pages run the same ones in the browser with the viewer's session (`repo-data.ts`), since only the
 * API's host ever sees that cookie. Each returns `now` so relative times match on both sides.
 */

import { newestVersionFirst } from "./versions";
import { filterQuery, type CommitFilter } from "./commit-filter";
import { patiently } from "./code-call";
import { ApiError, isBusy, isIndexing, isNotFound, type ChangesetSummary, type CodeApi, type HistoryPage, type Owner, type OwnerProfile, type Repo, type RunFilter, type Tree } from "./code-api";
import { authorName } from "./code-names";
import { topRepos } from "./owner-page";
import type { ReleasesApi } from "./releases-api";
import { parseChangeQuery, parseWorkQuery } from "./change-query";

/** The current time in Unix seconds. */
export const nowSeconds = () => Date.now() / 1000;

/** The value, or null on 404. */
export async function orNull<T>(p: Promise<T>): Promise<T | null> {
  try {
    return await p;
  } catch (e) {
    if (isNotFound(e)) return null;
    throw e;
  }
}

export interface OwnerLanding {
  /** `owner/name`. */
  repo: string;
  id: string;
  message: string;
  author: string;
  at: number;
}

/** What an owner's page loads. `landings` is an organisation's. */
export interface OwnerPage {
  owner: (Owner & { repos: Repo[] }) | null;
  landings: OwnerLanding[];
  profile: OwnerProfile | null;
  now: number;
}

/**
 * An owner's page: the owner, the repos this client can read of theirs and their profile
 * (followers, pins; a person's year of contributions and activity, an organisation's people). An
 * organisation's also has the newest changesets on the default branches of the repos its Overview
 * shows (three each), newest first. A repo whose log can't be read is left out of the landings and
 * a profile that can't be read is null: the page shows what it has, and neither fails it.
 */
export async function readOwner(code: CodeApi, name: string): Promise<OwnerPage> {
  const owner = await orNull(code.owner(name));
  if (!owner) return { owner, landings: [], profile: null, now: nowSeconds() };
  const profile = code.ownerProfile(owner.name).catch(() => null);
  if (owner.kind === "user") return { owner, landings: [], profile: await profile, now: nowSeconds() };
  const shown = topRepos(owner.repos).filter((r) => r.head);
  const logs = await Promise.all(shown.map((r) => code.log(r.full_name, { rev: r.default_branch, limit: 3 }).catch(() => null)));
  const landings = logs
    .flatMap((log, i) => (log?.items ?? []).map((c) => ({ repo: shown[i].full_name, id: c.id, message: c.message, author: authorName(c.author), at: c.author.time })))
    .sort((a, b) => b.at - a.at);
  return { owner, landings, profile: await profile, now: nowSeconds() };
}

const README = /^readme(\.(md|markdown|mdx|txt|rst))?$/i;
const IMAGE = /\.(png|jpe?g|gif|webp|avif|svg|ico|bmp)$/i;
/** What the browser plays (the API serves these as video and audio, inert). */
const VIDEO = /\.(mp4|m4v|webm|mov)$/i;
const AUDIO = /\.(mp3|m4a|ogg|oga|wav|flac)$/i;
export const MARKDOWN = /\.(md|markdown|mdx)$/i;
/** Text files larger than this get a download link instead of a view. */
const VIEW_MAX_BYTES = 2_000_000;
/** A notebook's pictures are most of it (base64 in its JSON): it reads up to this. */
const NOTEBOOK_MAX_BYTES = 10_000_000;
const viewMax = (path: string, plain: boolean) => (/\.ipynb$/i.test(path) && !plain ? NOTEBOOK_MAX_BYTES : VIEW_MAX_BYTES);
const PAGE = 50;

export interface Doc {
  html: string;
  path: string;
}

/**
 * A README (or any markdown file), rendered and sanitized by the API (see docs/code/http-api.md),
 * its code blocks highlighted and copyable. No `path`: the repo's own README (the root's, else
 * `.github/`'s or `docs/`'s).
 */
export async function readDoc(code: CodeApi, repo: string, rev: string, path?: string): Promise<Doc | null> {
  const doc = await orNull(code.readme(repo, rev, path));
  if (!doc) return null;
  const html = doc.html.includes("<pre") ? await (await import("./readme-code")).readmeCode(doc.html) : doc.html;
  return { html, path: doc.path };
}

export interface DirectoryData {
  tree: Tree;
  last: ChangesetSummary | null;
  readme: (Doc & { name: string }) | null;
  now: number;
}

/** The newest changeset at a path, for the line above it: a page has none while the server is busy. */
const newest = (code: CodeApi, repo: string, rev: string, path?: string) =>
  orNull(code.log(repo, { rev, path, limit: 1 })).catch((e) => {
    if (isBusy(e)) return null;
    throw e;
  });

/** A directory at a revision, its last change and its README; null when there's no such directory. */
export async function readDirectory(code: CodeApi, repo: string, rev: string, path: string): Promise<DirectoryData | null> {
  const [tree, log] = await Promise.all([orNull(code.tree(repo, rev, path, true)), newest(code, repo, rev, path || undefined)]);
  if (!tree) return null;
  const entry = tree.entries.find((e) => e.kind === "file" && README.test(e.name));
  // At the root the API picks it, in GitHub's order: `.github/`'s, the root's, `docs/`'s.
  const tucked = !path && tree.entries.some((e) => e.kind === "dir" && (e.name === ".github" || e.name === "docs"));
  // Its links stay on the branch you're on (`rev`), never pinned to this changeset.
  const doc = tucked ? await readDoc(code, repo, rev) : entry ? await readDoc(code, repo, rev, entry.path) : null;
  return { tree, last: log?.items[0] ?? null, readme: doc && { ...doc, name: doc.path === entry?.path ? entry.name : doc.path }, now: nowSeconds() };
}

export async function readHome(code: CodeApi, rel: ReleasesApi, repo: string, rev: string) {
  const [dir, log, release] = await Promise.all([readDirectory(code, repo, rev, ""), orNull(code.log(repo, { rev, limit: 8 })), orNull(rel.latest(repo)).catch(() => null)]);
  return { dir, landings: log?.items ?? [], release };
}

/** A page of a repo's releases (`before`: the last one of the page before), newest first. */
export async function readReleases(rel: ReleasesApi, repo: string, before?: string) {
  return { releases: await orNull(rel.list(repo, { before, limit: RELEASES_PAGE })), now: nowSeconds() };
}

/** How many releases a page shows. */
export const RELEASES_PAGE = 10;

export async function readRelease(rel: ReleasesApi, repo: string, tag: string) {
  return { release: await orNull(rel.byTag(repo, tag)), now: nowSeconds() };
}

/** The newest published release that isn't a prerelease (GitHub's `/releases/latest`), or null. */
export async function readLatestRelease(rel: ReleasesApi, repo: string) {
  return orNull(rel.latest(repo));
}

/** `lang` is the highlighter's id; `label` is the language as people write it. */
export type TextInfo = { lines: number; lang: string | null; label: string | null; highlighted: boolean };
export type FileView =
  | { kind: "image" }
  /** Played from its raw address, streamed (never read whole to be shown). */
  | { kind: "media"; media: "video" | "audio" }
  | { kind: "binary" }
  | { kind: "large" }
  | { kind: "markdown"; info: TextInfo; doc: Doc | null }
  /** A Jupyter notebook's cells (`lib/notebook.ts`), each code cell's lines highlighted where it's small enough. */
  | {
      kind: "notebook";
      info: TextInfo;
      notebook: import("./notebook").Notebook;
      tokens: (import("./highlight").Token[][] | null)[];
      /** Its markdown cells as roll renders them (math, pictures; sanitized), cell by cell; null when
       *  that couldn't be read (the cells show as plain markdown). */
      html: (string | null)[] | null;
    }
  /** A CSV or TSV file as rows (the first its header), bounded (`lib/csv.ts`). */
  | { kind: "table"; info: TextInfo; table: import("./csv").Table }
  | { kind: "code"; info: TextInfo; text: string; tokens: import("./highlight").Token[][] | null; outline: import("./highlight").FileSymbol[] };

export interface FileData {
  changeset: string | null;
  last: ChangesetSummary | null;
  now: number;
  size: number;
  view: FileView;
}

/** One file, prepared for the page: only what it shows leaves the reader, never the bytes. */
export async function readBlob(code: CodeApi, repo: string, rev: string, path: string, plain: boolean): Promise<FileData | null> {
  // What it is first (a HEAD): an image shows from its raw address and a file too big to show is
  // only said to be, so neither is downloaded here (a 1 GB binary is never pulled to be shown).
  const [head, log] = await Promise.all([orNull(code.blobHead(repo, rev, path)), newest(code, repo, rev, path)]);
  if (!head) return null;
  const at = { changeset: head.changeset ?? log?.items[0]?.id ?? null, last: log?.items[0] ?? null, now: nowSeconds(), size: head.size };
  // A picture shows as one; an SVG's source is text too (Code: `?plain=1`).
  if (IMAGE.test(path) && !(plain && /\.svg$/i.test(path))) return { ...at, view: { kind: "image" } };
  if (VIDEO.test(path) || AUDIO.test(path)) return { ...at, view: { kind: "media", media: VIDEO.test(path) ? "video" : "audio" } };
  if (head.size > viewMax(path, plain)) return { ...at, view: { kind: "large" } };
  const blob = await orNull(code.blob(repo, head.changeset ?? rev, path));
  if (!blob) return null;
  const changeset = blob.changeset ?? at.changeset;
  const size = blob.bytes.byteLength;
  const binary = blob.bytes.subarray(0, 8000).includes(0);
  const base = { ...at, changeset, size };
  if (binary || size > viewMax(path, plain)) return { ...base, view: { kind: binary ? "binary" : "large" } };

  const { highlightFile, HIGHLIGHT_MAX_BYTES, languageFor, languageName } = await import("./highlight");
  const text = new TextDecoder().decode(blob.bytes);
  const lang = languageFor(path);
  const info = { lines: text.replace(/\n$/, "").split("\n").length, lang, label: lang && languageName(lang), highlighted: size <= HIGHLIGHT_MAX_BYTES };
  if (MARKDOWN.test(path) && !plain) return { ...base, view: { kind: "markdown", info, doc: await readDoc(code, repo, rev, path) } };
  if (/\.ipynb$/i.test(path) && !plain) {
    const { parseNotebook, notebookExtension } = await import("./notebook");
    const notebook = parseNotebook(text);
    if (notebook) {
      const ext = notebookExtension(notebook.lang);
      const cellLang = ext ? languageFor(`cell.${ext}`) : null;
      // Highlighted while the code read stays under one file's limit.
      let budget = HIGHLIGHT_MAX_BYTES;
      const tokens: (import("./highlight").Token[][] | null)[] = [];
      for (const c of notebook.cells) {
        if (c.kind !== "code" || !cellLang || c.source.length > budget) {
          tokens.push(null);
          continue;
        }
        budget -= c.source.length;
        tokens.push((await highlightFile(c.source, cellLang))?.tokens ?? null);
      }
      const rendered = await orNull(code.notebook(repo, changeset ?? rev, path));
      let html: (string | null)[] | null = null;
      if (rendered && rendered.cells.length === notebook.cells.length) {
        const { readmeCode } = await import("./readme-code");
        html = await Promise.all(rendered.cells.map((h) => (h?.includes("<pre") ? readmeCode(h) : h)));
      }
      return { ...base, view: { kind: "notebook", info, notebook, tokens, html } };
    }
  }
  // Past here it's text shown whole: a notebook that didn't parse stays to the file limit.
  if (size > VIEW_MAX_BYTES) return { ...base, view: { kind: "large" } };
  if (/\.(csv|tsv)$/i.test(path) && !plain) {
    const table = (await import("./csv")).parseTable(text, path);
    if (table) return { ...base, view: { kind: "table", info, table } };
  }
  const lit = await highlightFile(text, lang);
  return { ...base, view: { kind: "code", info, text, tokens: lit?.tokens ?? null, outline: lit?.outline ?? [] } };
}

/** Whether `rev` names a branch, tag or changeset here: one history entry asked for (a cheap probe). */
export async function readRevisionExists(code: CodeApi, repo: string, rev: string): Promise<boolean> {
  return (await orNull(code.log(repo, { rev, limit: 1 }))) !== null;
}

export async function readRefsWithin(code: CodeApi, repo: string, path: string): Promise<string[]> {
  return ((await orNull(code.refsWithin(repo, path))) ?? []).map((r) => r.name);
}

export async function readCommits(code: CodeApi, repo: string, rev: string, path?: string, cursor?: string, filter: CommitFilter = {}) {
  // A path's history follows its renames (`path` is where this page starts: the cursor's name).
  const asked = () => code.log(repo, { rev, path, limit: PAGE, cursor, ...filterQuery(filter), follow: path ? 1 : undefined });
  let busy: string | undefined;
  const page = await orNull(patiently(asked)).catch((e): HistoryPage => {
    if (!isBusy(e)) throw e;
    busy = e.message;
    return { items: [], cursor: null };
  });
  // Only the refs at this page's changesets (a repo can have tens of thousands of tags).
  const refs = page?.items.length ? await code.refs(repo, page.items.map((i) => i.id)).catch(() => null) : null;
  return { page, now: nowSeconds(), limit: PAGE, busy, marks: page && refs ? refMarks(page.items, refs) : {} };
}

/** A ref at a changeset of a page: a branch, or a tag (its name without `refs/tags/`). */
export interface RefMark {
  name: string;
  tag: boolean;
}

/** The branches and tags at each of `items` (GitHub's commit list marks), branches first. */
export function refMarks(items: { id: string }[], refs: { name: string; changeset: string }[]): Record<string, RefMark[]> {
  const on = new Set(items.map((i) => i.id));
  const out: Record<string, RefMark[]> = {};
  for (const r of refs) {
    if (!on.has(r.changeset)) continue;
    const tag = r.name.startsWith("refs/tags/");
    // Anything else under `refs/` isn't a branch or a tag a person names.
    if (!tag && r.name.startsWith("refs/")) continue;
    (out[r.changeset] ??= []).push({ name: tag ? r.name.slice("refs/tags/".length) : r.name, tag });
  }
  for (const marks of Object.values(out)) marks.sort((a, b) => Number(a.tag) - Number(b.tag) || a.name.localeCompare(b.name));
  return out;
}

/** The most refs the Branches page reads the latest changeset of (one read each, eight at a time). */
export const BRANCHES_READ = 60;

/** A repo's branches and tags (GitHub's Branches and Tags), each with its latest changeset when it's among the first BRANCHES_READ. */
export async function readBranches(code: CodeApi, rel: ReleasesApi, repo: string) {
  // Which tags have a release (the newest 100 the caller sees): a tag's row links to its own; and
  // each branch's open pull request (the newest 200 open), named on its row.
  const [refs, releases, open] = await Promise.all([orNull(code.refs(repo)), rel.list(repo, { limit: 100 }).catch(() => []), code.changes(repo, "open").catch(() => [])]);
  const changes: Record<string, { number: number; title: string }> = {};
  if (!refs) return { refs: null, released: [], changes, now: nowSeconds() };
  for (const c of open) if (c.branch && !changes[c.branch]) changes[c.branch] = { number: c.number, title: c.title };
  const latest = new Map<string, ChangesetSummary | null>();
  // The refs shown first: every branch, then the newest tags (Tags is newest version first).
  const tag = (n: string) => n.startsWith("refs/tags/");
  const order = [...refs.filter((r) => !tag(r.name)), ...refs.filter((r) => tag(r.name)).sort((a, b) => newestVersionFirst(a.name.slice(10), b.name.slice(10)))];
  const queue = order.slice(0, BRANCHES_READ);
  await Promise.all(
    Array.from({ length: 8 }, async () => {
      for (let r = queue.shift(); r; r = queue.shift()) latest.set(r.name, (await orNull(code.log(repo, { rev: r.name, limit: 1 })))?.items[0] ?? null);
    }),
  );
  return { refs: refs.map((r) => ({ ...r, latest: latest.get(r.name) ?? null })), released: releases.map((x) => x.tag), changes, now: nowSeconds() };
}

/** Two revisions compared: the changesets on head since base, and the files they change; null when
 *  either isn't a revision. */
export async function readCompare(code: CodeApi, repo: string, base: string, head: string) {
  try {
    return { cmp: await code.compare(repo, base, head), now: nowSeconds(), problem: null };
  } catch (e) {
    // A side that isn't a revision (404) or is an ambiguous prefix (400): said on the page.
    if (isNotFound(e) || (e instanceof ApiError && e.status === 400)) return { cmp: null, now: nowSeconds(), problem: e instanceof Error ? e.message : null };
    throw e;
  }
}

export async function readChangeset(code: CodeApi, repo: string, id: string) {
  return { cs: await orNull(code.changeset(repo, id)), now: nowSeconds() };
}

/** The pull request list's tabs: which states each asks the server for. */
export type ChangeTab = "open" | "landed" | "closed" | "all";
const TAB_STATES: Record<ChangeTab, string | undefined> = { open: "open,queued,conflict", landed: "landed", closed: "closed", all: undefined };
/** What one ask returns at most (roll code's list): a tab that reaches it says it shows the newest. */
export const CHANGES_PAGE = 200;

/** A tab's pull requests, a page at a time, asked of the server by state (the newest 200 of every
 *  state, filtered here, left an older open one out of Open) and by the search box (`q`: title
 *  words and GitHub's qualifiers, `change-query.ts`). `capped`: there may be more, the next page
 *  is `before` the last one's number. */
export async function readChanges(code: CodeApi, repo: string, tab: ChangeTab = "open", page: { before?: number; page?: number; q?: string } = {}) {
  const query = parseChangeQuery(page.q);
  // A `sort:` the person chose pages by number (`before` follows only the newest-first order).
  const changes = (await orNull(code.changes(repo, TAB_STATES[tab], { before: query.sort ? undefined : page.before, page: page.page, ...query }))) ?? [];
  return { changes, capped: changes.length >= CHANGES_PAGE, now: nowSeconds() };
}

export async function readChange(code: CodeApi, repo: string, number: string) {
  const c = await orNull(code.change(repo, number));
  if (!c) return null;
  // Reviews are extra: a server without them (or a hiccup) still shows the change.
  const soft = <T>(p: Promise<T>) => p.catch(() => null);
  const [diff, reviews, threads, status, statuses] = await Promise.all([
    orNull(code.compare(repo, c.base, c.head)),
    soft(code.reviews(c.id)),
    soft(code.threads(c.id)),
    soft(code.reviewStatus(c.id)),
    soft(code.statuses(repo, c.head)),
  ]);
  return { c, diff, reviews, threads, status, statuses, now: nowSeconds() };
}

/** A repo's CI runs (one page, filtered as the API filters), its checks' names for the filter, and
 *  where its default branch and roll's savings stand. */
export async function readRuns(code: CodeApi, repo: string, filter: RunFilter) {
  const [list, ci, green] = await Promise.all([
    code.ciRuns(repo, { ...filter, limit: 50 }).catch((e) => {
      // A change that isn't the repo's (404) or a filter it refuses (400): no page, said on it.
      if (isNotFound(e) || (e instanceof ApiError && e.status === 400)) return null;
      throw e;
    }),
    code.ci(repo).catch(() => null),
    code.green(repo).catch(() => null),
  ]);
  return { list, checks: ci?.checks.map((c) => c.name) ?? [], counters: ci?.counters ?? null, green, now: nowSeconds() };
}

/** One CI run's record. */
export async function readRun(code: CodeApi, repo: string, number: string) {
  const n = Number(number);
  return { run: Number.isInteger(n) && n > 0 ? await orNull(code.ciRun(repo, n)) : null, now: nowSeconds() };
}

/** The issue list's tabs: which states each asks the server for. */
export type WorkTab = "active" | "done" | "closed" | "all";
const WORK_STATES: Record<WorkTab, string | undefined> = { active: "open,claimed,review", done: "done", closed: "closed", all: undefined };
/** What one ask returns at most: a tab that reaches it pages on with `before`. */
export const WORK_PAGE = 500;

/** A tab's issues, a page at a time, from the server by state and title (one ask of every state
 *  held the oldest 500 by state and priority: the newest closed issue wasn't there). */
export async function readWork(code: CodeApi, repo: string, tab: WorkTab = "active", page: { before?: number; page?: number; q?: string } = {}) {
  const query = parseWorkQuery(page.q);
  const items = (await orNull(code.work(repo, { state: WORK_STATES[tab], before: query.sort ? undefined : page.before, page: page.page, ...query }))) ?? [];
  return { items, capped: items.length >= WORK_PAGE, now: nowSeconds() };
}

/** One issue by its number; null where there's none. */
export async function readWorkItem(code: CodeApi, repo: string, number: number) {
  return { item: await orNull(code.workItem(repo, number)), now: nowSeconds() };
}

/** `more`: up to the API's 500 matches rather than its first 100. `after`: where an earlier answer stopped. */
export type Query = { q: string; regex: boolean; case: boolean; path: string; rev: string; more?: boolean; after?: string };

export async function runSearch(code: CodeApi, repo: string, query: Query) {
  try {
    const result = await code.search(repo, {
      q: query.q,
      regex: query.regex,
      case: query.case,
      path: query.path || undefined,
      rev: query.rev || undefined,
      limit: query.more ? 500 : undefined,
      after: query.after || undefined,
      // Two lines around each match (GitHub's search shows its surroundings).
      context: 2,
    });
    return { result };
  } catch (e) {
    // A bad pattern, or a revision that doesn't exist: said on the page, not an error page.
    if (e instanceof ApiError && (e.status === 400 || (e.status === 404 && query.rev))) return { error: e.message };
    if (isIndexing(e)) return { indexing: true as const };
    if (isBusy(e)) return { busy: e.message };
    throw e;
  }
}
