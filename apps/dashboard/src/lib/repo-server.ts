/**
 * The public repo pages' server functions (home, files, history, changes, work, search). Their
 * loaders `await import()` this module, so the server-function runtime loads with a repo page
 * instead of in every page's entry. Requests go to `ROLL_API_URL` anonymously, through
 * `code-server.ts`.
 */

import { createServerFn } from "@tanstack/react-start";
import { ApiError, type ChangesetSummary } from "./code-api";
import { nowSeconds, orNull, readDirectory, readDoc, serverCode, type Doc } from "./code-server";
import { highlight, HIGHLIGHT_MAX_BYTES, languageFor, type Token } from "./highlight";

export const loadHome = createServerFn({ method: "GET" })
  .validator((d: { repo: string; rev: string }) => d)
  .handler(async ({ data: { repo, rev } }) => {
    const [dir, log] = await Promise.all([readDirectory(repo, rev, ""), orNull(serverCode().log(repo, { rev, limit: 8 }))]);
    return { dir, landings: log?.items ?? [] };
  });

const IMAGE = /\.(png|jpe?g|gif|webp|avif|svg|ico|bmp)$/i;
export const MARKDOWN = /\.(md|markdown|mdx)$/i;
/** Text files larger than this get a download link instead of a view. */
const VIEW_MAX_BYTES = 2_000_000;

type TextInfo = { lines: number; lang: string | null; highlighted: boolean };
type FileView =
  | { kind: "image" }
  | { kind: "binary" }
  | { kind: "large" }
  | { kind: "markdown"; info: TextInfo; doc: Doc | null }
  | { kind: "code"; info: TextInfo; text: string; tokens: Token[][] | null };

interface FileData {
  changeset: string | null;
  last: ChangesetSummary | null;
  now: number;
  size: number;
  view: FileView;
}

/** One file, read and prepared on the server: the bytes never leave it, only what the page shows. */
export const loadBlob = createServerFn({ method: "GET" })
  .validator((d: { repo: string; rev: string; path: string; plain: boolean }) => d)
  .handler(async ({ data: { repo, rev, path, plain } }): Promise<FileData | null> => {
    const code = serverCode();
    const [blob, log] = await Promise.all([code.blob(repo, rev, path), orNull(code.log(repo, { rev, path, limit: 1 }))]);
    if (!blob) return null;
    const changeset = blob.changeset ?? log?.items[0]?.id ?? null;
    const size = blob.bytes.byteLength;
    const binary = blob.bytes.subarray(0, 8000).includes(0);
    const base = { changeset, last: log?.items[0] ?? null, now: nowSeconds(), size };
    if (IMAGE.test(path)) return { ...base, view: { kind: "image" } };
    if (binary || size > VIEW_MAX_BYTES) return { ...base, view: { kind: binary ? "binary" : "large" } };

    const text = new TextDecoder().decode(blob.bytes);
    const lang = languageFor(path);
    const info = { lines: text.replace(/\n$/, "").split("\n").length, lang, highlighted: size <= HIGHLIGHT_MAX_BYTES };
    if (MARKDOWN.test(path) && !plain) return { ...base, view: { kind: "markdown", info, doc: await readDoc(repo, changeset ?? rev, path) } };
    return { ...base, view: { kind: "code", info, text, tokens: await highlight(text, lang) } };
  });

const PAGE = 50;

export const loadCommits = createServerFn({ method: "GET" })
  .validator((d: { repo: string; rev: string; path?: string; cursor?: string }) => d)
  .handler(async ({ data: { repo, rev, path, cursor } }) => ({
    page: await orNull(serverCode().log(repo, { rev, path, limit: PAGE, cursor })),
    now: nowSeconds(),
  }));

export const loadChangeset = createServerFn({ method: "GET" })
  .validator((d: { repo: string; id: string }) => d)
  .handler(async ({ data: { repo, id } }) => ({ cs: await orNull(serverCode().changeset(repo, id)), now: nowSeconds() }));

export const loadChanges = createServerFn({ method: "GET" })
  .validator((repo: string) => repo)
  .handler(async ({ data: repo }) => ({ changes: (await orNull(serverCode().changes(repo))) ?? [], now: nowSeconds() }));

export const loadChange = createServerFn({ method: "GET" })
  .validator((d: { repo: string; number: string }) => d)
  .handler(async ({ data: { repo, number } }) => {
    const code = serverCode();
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
  });

export const loadWork = createServerFn({ method: "GET" })
  .validator((repo: string) => repo)
  .handler(async ({ data: repo }) => ({ items: (await orNull(serverCode().work(repo))) ?? [], now: nowSeconds() }));

export type Query = { q: string; regex: boolean; case: boolean; path: string; rev: string };

export const search = createServerFn({ method: "GET" })
  .validator((d: { repo: string; query: Query }) => d)
  .handler(async ({ data: { repo, query } }) => {
    try {
      const result = await serverCode().search(repo, {
        q: query.q,
        regex: query.regex,
        case: query.case,
        path: query.path || undefined,
        rev: query.rev || undefined,
      });
      return { result };
    } catch (e) {
      // A bad pattern, or a revision that doesn't exist: said on the page, not an error page.
      if (e instanceof ApiError && (e.status === 400 || (e.status === 404 && query.rev))) return { error: e.message };
      throw e;
    }
  });
