import { codeApi, isNotFound } from "@/lib/code-api";

const MAX_RESULTS = 50;
/** Without a paths endpoint, walk at most this many directories. */
const MAX_DIRS = 300;

export interface AllPaths {
  paths: string[];
  truncated: boolean;
}

/** Read once per `repo@rev`, `rev` the changeset a page read (a landing reads anew): the finder
 *  and the tree's filter ask for the same list. */
const read = new Map<string, Promise<AllPaths>>();
export function loadPaths(repo: string, rev: string): Promise<AllPaths> {
  const key = `${repo}@${rev}`;
  let p = read.get(key);
  if (!p) {
    p = walkPaths(repo, rev).catch((e) => {
      read.delete(key);
      throw e;
    });
    read.set(key, p);
  }
  return p;
}

/** The best matches for what was typed, best first; with nothing typed, the first paths as they come. */
export function matchPaths(all: string[], typed: string, max = MAX_RESULTS): { path: string; hits: number[] }[] {
  const query = typed.trim().toLowerCase().replace(/\s+/g, "");
  if (!query) return all.slice(0, max).map((p) => ({ path: p, hits: [] }));
  const scored: { path: string; hits: number[]; score: number }[] = [];
  let whole = false;
  for (const p of all) {
    const as = asTyped(p, query);
    // One that has the very word leaves out those that only have its letters somewhere.
    if (as && !whole) {
      whole = true;
      scored.length = 0;
    }
    const s = as ?? (whole ? null : score(p, query));
    if (s) scored.push({ path: p, ...s });
  }
  return scored.sort((a, b) => b.score - a.score).slice(0, max);
}

/** Every file path at `rev`: the paths endpoint, or a bounded walk of the tree API. */
async function walkPaths(repo: string, rev: string): Promise<AllPaths> {
  try {
    const p = await codeApi.paths(repo, rev);
    return { paths: p.paths, truncated: p.truncated };
  } catch (e) {
    if (!isNotFound(e)) throw e;
  }
  const paths: string[] = [];
  const queue = [""];
  let walked = 0;
  while (queue.length && walked < MAX_DIRS) {
    const batch = queue.splice(0, 6);
    walked += batch.length;
    const trees = await Promise.all(batch.map((d) => codeApi.tree(repo, rev, d).catch(() => null)));
    for (const t of trees) {
      for (const e of t?.entries ?? []) {
        if (e.kind === "dir") queue.push(e.path);
        else if (e.kind === "file" || e.kind === "symlink") paths.push(e.path);
      }
    }
  }
  return { paths, truncated: queue.length > 0 };
}

/** What was typed stands in the path as it is: in the file's name before its folders, and at the start of a word first. */
function asTyped(path: string, q: string): { score: number; hits: number[] } | null {
  const lower = path.toLowerCase();
  const nameStart = lower.lastIndexOf("/") + 1;
  let i = lower.indexOf(q, nameStart);
  const named = i !== -1;
  if (!named) i = lower.indexOf(q);
  if (i === -1) return null;
  const starts = i === nameStart ? 40 : i === 0 || /[/\-_.]/.test(lower[i - 1]) ? 20 : 0;
  return { score: (named ? 100 : 0) + starts - path.length * 0.02, hits: Array.from(q, (_, n) => i + n) };
}

/** Subsequence match, scored for consecutive runs and hits in the file name. */
function score(path: string, q: string): { score: number; hits: number[] } | null {
  const lower = path.toLowerCase();
  const nameStart = lower.lastIndexOf("/") + 1;
  const hits: number[] = [];
  let s = 0;
  let from = 0;
  let prev = -2;
  for (const ch of q) {
    const i = lower.indexOf(ch, from);
    if (i === -1) return null;
    hits.push(i);
    s += i === prev + 1 ? 6 : 1;
    if (i >= nameStart) s += 3;
    if (i === nameStart || lower[i - 1] === "/" || lower[i - 1] === "-" || lower[i - 1] === "_" || lower[i - 1] === ".") s += 4;
    prev = i;
    from = i + 1;
  }
  return { score: s - path.length * 0.02, hits };
}

export function Highlighted({ text, hits }: { text: string; hits: number[] }) {
  const set = new Set(hits);
  return (
    <>
      {[...text].map((c, i) =>
        set.has(i) ? (
          <span key={i} className="text-fg">
            {c}
          </span>
        ) : (
          c
        ),
      )}
    </>
  );
}
